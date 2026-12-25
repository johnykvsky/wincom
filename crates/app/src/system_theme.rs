//! The theme "auto": light or dark like the desktop.
use eframe::egui::{self, Theme};

/// The value of the setting `theme` that follows the desktop.
pub const AUTO: &str = "auto";

/// Name of the theme to load for the setting `name`. Dark, wincom's default, when the desktop does not tell.
fn name_for(name: &str, desktop: impl FnOnce() -> Option<Theme>) -> &str {
    if name != AUTO {
        return name;
    }
    match desktop() {
        Some(Theme::Light) => "light",
        _ => "dark",
    }
}

pub use linux::System;

/// winit does not report it on Linux, so this asks the desktop portal, and follows changes.
mod linux {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering::Relaxed};
    use std::sync::{mpsc, Arc, OnceLock};
    use std::time::Duration;
    use zbus::export::ordered_stream::OrderedStreamExt as _;
    use zbus::message::Type;
    use zbus::{Connection, MatchRule, MessageStream, OwnedVariant, Variant};

    const SERVICE: &str = "org.freedesktop.portal.Desktop";
    const PATH: &str = "/org/freedesktop/portal/desktop";
    const INTERFACE: &str = "org.freedesktop.portal.Settings";
    const APPEARANCE: (&str, &str) = ("org.freedesktop.appearance", "color-scheme");
    const GTK_THEME: (&str, &str) = ("org.gnome.desktop.interface", "gtk-theme");

    /// How long the first question may hold up the window, so that it does not open in the wrong theme.
    const FIRST_ANSWER: Duration = Duration::from_millis(200);

    const UNKNOWN: u8 = 0;
    const LIGHT: u8 = 1;
    const DARK: u8 = 2;

    /// Asks only once "auto" is used; then a thread listens until the app ends.
    #[derive(Default)]
    pub struct System(OnceLock<Arc<AtomicU8>>);

    impl System {
        pub fn resolve<'a>(&self, name: &'a str, ctx: &egui::Context) -> &'a str {
            name_for(name, || {
                match self.0.get_or_init(|| follow(ctx)).load(Relaxed) {
                    LIGHT => Some(Theme::Light),
                    DARK => Some(Theme::Dark),
                    _ => None,
                }
            })
        }
    }

    fn follow(ctx: &egui::Context) -> Arc<AtomicU8> {
        let seen = Arc::new(AtomicU8::new(UNKNOWN));
        let (store, ctx) = (seen.clone(), ctx.clone());
        let (tx, first) = mpsc::channel();
        std::thread::spawn(move || {
            // without a session bus or portal the theme just stays unknown
            let _ = zbus::block_on(async {
                let bus = Connection::session().await?;
                watch(&bus, |theme| {
                    let theme = match theme {
                        None => UNKNOWN,
                        Some(Theme::Light) => LIGHT,
                        Some(Theme::Dark) => DARK,
                    };
                    if store.swap(theme, Relaxed) != theme {
                        ctx.request_repaint();
                    }
                    let _ = tx.send(());
                })
                .await
            });
        });
        let _ = first.recv_timeout(FIRST_ANSWER);
        seen
    }

    /// Reports the theme now and after each change, until the connection ends.
    async fn watch(bus: &Connection, mut report: impl FnMut(Option<Theme>)) -> zbus::Result<()> {
        let rule = MatchRule::builder()
            .msg_type(Type::Signal)
            .sender(SERVICE)
            .interface(INTERFACE)
            .member("SettingChanged")
            .build()?;
        // Listen before asking, so that no change is missed.
        let mut changes = MessageStream::for_match_rule(rule, bus, None).await?;
        report(ask(bus).await);
        while let Some(change) = changes.next().await {
            let change = change?;
            let body = change.body();
            let Ok((space, key, _)) = body.deserialize::<(String, String, OwnedVariant)>() else {
                continue;
            };
            if [APPEARANCE, GTK_THEME].contains(&(space.as_str(), key.as_str())) {
                report(ask(bus).await);
            }
        }
        Ok(())
    }

    async fn ask(bus: &Connection) -> Option<Theme> {
        let scheme = match read(bus, APPEARANCE).await {
            Some(Variant::U32(scheme)) => Some(scheme),
            _ => None,
        };
        let gtk = match read(bus, GTK_THEME).await {
            Some(Variant::Str(name)) => Some(name.to_string()),
            _ => None,
        };
        resolve(scheme, gtk.as_deref())
    }

    async fn read(bus: &Connection, setting: (&str, &str)) -> Option<Variant<'static>> {
        let reply = bus
            .call_method(Some(SERVICE), PATH, Some(INTERFACE), "Read", &setting)
            .await
            .ok()?;
        let mut value = Variant::from(reply.body().deserialize::<OwnedVariant>().ok()?);
        // `Read` wraps its answer in one variant more than needed.
        while let Variant::Variant(inner) = value {
            value = *inner;
        }
        Some(value)
    }

    /// 1 is dark, 2 is light, 0 is "no preference". Desktops that only have a dark
    /// GTK theme, such as Cinnamon, can report 0: then the name of the theme decides.
    fn resolve(scheme: Option<u32>, gtk: Option<&str>) -> Option<Theme> {
        match scheme {
            Some(1) => Some(Theme::Dark),
            Some(2) => Some(Theme::Light),
            _ => gtk.map(|name| Theme::from_dark_mode(name.to_lowercase().contains("dark"))),
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use std::io::{BufRead, BufReader};
        use std::process::{Child, Command, Stdio};
        use std::sync::mpsc::channel;
        use std::time::Duration;
        use zbus::connection::Builder;

        /// A bus of its own, so that the test does not depend on the desktop.
        struct Bus(Child, String);

        impl Bus {
            fn start() -> Self {
                let mut child = Command::new("dbus-daemon")
                    .args(["--session", "--nofork", "--print-address"])
                    .stdout(Stdio::piped())
                    .spawn()
                    .expect("dbus-daemon is needed for this test");
                let mut address = String::new();
                let out = child.stdout.take().unwrap();
                BufReader::new(out).read_line(&mut address).unwrap();
                Self(child, address.trim().into())
            }
        }

        impl Drop for Bus {
            fn drop(&mut self) {
                let _ = self.0.kill();
                let _ = self.0.wait();
            }
        }

        struct Portal(u32);

        #[zbus::interface(name = "org.freedesktop.portal.Settings")]
        impl Portal {
            fn read(&self, space: &str, key: &str) -> zbus::fdo::Result<Variant<'static>> {
                if (space, key) == APPEARANCE {
                    Ok(Variant::Variant(Box::new(Variant::U32(self.0))))
                } else {
                    Err(zbus::fdo::Error::Failed("unknown".into()))
                }
            }
        }

        #[test]
        fn follows_the_desktop() {
            let bus = Bus::start();
            let connect = || Builder::address(bus.1.as_str());
            let portal = connect().name(SERVICE).serve_at(PATH, Portal(1));
            let portal = zbus::block_on(portal.build()).unwrap();
            let ours = zbus::block_on(connect().build()).unwrap();
            let (sender, themes) = channel();
            std::thread::spawn(move || {
                zbus::block_on(watch(&ours, |theme| sender.send(theme).unwrap()))
            });
            let next = || themes.recv_timeout(Duration::from_secs(10)).unwrap();
            assert_eq!(next(), Some(Theme::Dark));

            zbus::block_on(async {
                let settings = portal.object_server().interface::<_, Portal>(PATH).await;
                settings.unwrap().get_mut().await.0 = 2;
                let change = (APPEARANCE.0, APPEARANCE.1, Variant::U32(2));
                portal
                    .emit_signal(None::<&str>, PATH, INTERFACE, "SettingChanged", &change)
                    .await
                    .unwrap();
            });
            assert_eq!(next(), Some(Theme::Light));
        }

        #[test]
        fn only_auto_asks_the_desktop() {
            assert_eq!(name_for("mine", || unreachable!()), "mine");
            assert_eq!(name_for(AUTO, || Some(Theme::Light)), "light");
            assert_eq!(name_for(AUTO, || Some(Theme::Dark)), "dark");
            assert_eq!(name_for(AUTO, || None), "dark");
        }

        #[test]
        fn the_gtk_theme_decides_without_a_preference() {
            assert_eq!(resolve(Some(1), Some("Adwaita")), Some(Theme::Dark));
            assert_eq!(resolve(Some(2), Some("Adwaita-dark")), Some(Theme::Light));
            assert_eq!(resolve(Some(0), Some("Mint-Y-Dark")), Some(Theme::Dark));
            assert_eq!(resolve(None, Some("Adwaita")), Some(Theme::Light));
            assert_eq!(resolve(None, None), None);
        }
    }
}
