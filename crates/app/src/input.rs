//! Keyboard handling and quick search.
use super::*;

/// egui reports Ctrl+C / Ctrl+X / Ctrl+V as clipboard events instead of key presses: the key to look up in the key map.
pub(super) fn clipboard_key(ev: &Event) -> Option<Key> {
    match ev {
        Event::Copy => Some(Key::C),
        Event::Cut => Some(Key::X),
        // whatever the system clipboard holds: the files to paste are remembered by wincom itself
        Event::Paste(_) | Event::PasteImage(_) => Some(Key::V),
        _ => None,
    }
}

impl App {
    pub(super) fn handle_input(&mut self, ctx: &egui::Context) {
        let events = ctx.input(|i| i.events.clone());
        for ev in events {
            match ev {
                Event::Key {
                    key,
                    pressed: true,
                    modifiers,
                    ..
                } => self.on_key(ctx, key, modifiers),
                Event::Text(t) => self.on_text(&t),
                ev => {
                    if let Some(key) = clipboard_key(&ev) {
                        self.on_key(ctx, key, egui::Modifiers::COMMAND);
                    }
                }
            }
        }
    }

    pub(super) fn on_key(&mut self, ctx: &egui::Context, key: Key, m: egui::Modifiers) {
        let typing = self.quick.is_some();
        // while quick-searching, Up/Down jump to the previous/next match
        if self.quick.is_some() && !m.command && !m.alt && !m.shift {
            match key {
                Key::ArrowDown => return self.quick_next(1),
                Key::ArrowUp => return self.quick_next(-1),
                _ => {}
            }
        }
        match key {
            Key::Escape => {
                // first ends quick search, then closes the operations window
                if self.quick.take().is_none() {
                    self.ops_window = false;
                }
                return;
            }
            Key::Backspace if typing && !m.command => {
                if let Some(q) = &mut self.quick {
                    q.pop();
                    if q.is_empty() {
                        self.quick = None;
                    } else {
                        self.quick_jump();
                    }
                }
                return;
            }
            Key::Enter if !m.command && !m.shift => {
                if self.quick.take().is_some() {
                    self.action(Action::Open);
                    return;
                }
                // the operations window's default button is Close
                if self.ops_window && !m.alt {
                    self.ops_window = false;
                    return;
                }
            }
            Key::Space if typing => return,
            _ => {}
        }
        if let Some(&a) = self.keymap.by_key.get(&keys::combo(key, &m)) {
            if a == Action::Quit {
                self.ask_quit(ctx);
            } else {
                self.action(a);
            }
        }
    }

    pub(super) fn on_text(&mut self, s: &str) {
        let s: String = s.chars().filter(|c| !c.is_control()).collect();
        if s.is_empty() {
            return;
        }
        if self.quick.is_none() {
            match s.as_str() {
                "+" => return self.action(Action::SelectMask),
                "-" => return self.action(Action::UnselectMask),
                "*" => return self.action(Action::InvertSelection),
                _ => {}
            }
        }
        if self.quick.is_some() {
            self.quick.as_mut().unwrap().push_str(&s);
            self.quick_jump();
        } else if s.trim().is_empty() {
        } else if self.cfg.quick_search_letters {
            // Total Commander style: typing letters jumps to the first matching file
            self.quick = Some(s);
            self.quick_jump();
        }
    }

    pub(super) fn quick_jump(&mut self) {
        let Some(q) = self.quick.clone() else { return };
        let q = q.to_lowercase();
        let t = self.tab();
        // keep the cursor where it is if it already matches (refining a search should not jump away)
        if t.current()
            .is_some_and(|e| !e.is_parent && e.name_lower.starts_with(&q))
        {
            return;
        }
        if let Some(i) = t
            .entries
            .iter()
            .position(|e| !e.is_parent && e.name_lower.starts_with(&q))
        {
            t.set_cursor(i as isize);
        }
    }

    /// Jumps to the next (dir > 0) or previous match of the quick-search text, wrapping around.
    pub(super) fn quick_next(&mut self, dir: isize) {
        let Some(q) = self.quick.clone() else { return };
        let q = q.to_lowercase();
        let t = self.tab();
        let hits: Vec<usize> = (0..t.entries.len())
            .filter(|&i| !t.entries[i].is_parent && t.entries[i].name_lower.starts_with(&q))
            .collect();
        if hits.is_empty() {
            return;
        }
        let c = t.cursor;
        let next = if dir > 0 {
            hits.iter().copied().find(|&i| i > c).unwrap_or(hits[0])
        } else {
            hits.iter()
                .rev()
                .copied()
                .find(|&i| i < c)
                .unwrap_or(*hits.last().unwrap())
        };
        t.set_cursor(next as isize);
    }

    pub(super) fn quick_miss(&mut self) -> bool {
        let Some(q) = self.quick.clone() else {
            return false;
        };
        let q = q.to_lowercase();
        !self
            .tab()
            .entries
            .iter()
            .any(|e| !e.is_parent && e.name_lower.starts_with(&q))
    }
}
