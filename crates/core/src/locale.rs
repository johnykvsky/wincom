//! The country of the user, to guess the encoding of old names and texts.

/// Is this a country where DOS used code page 852 and Windows uses 1250?
pub(crate) fn is_central_european() -> bool {
    central_european(std::env::vars_os().filter_map(|(k, v)| {
        let k = k.to_str()?;
        (k == "LANG" || k.starts_with("LC_")).then(|| v.to_string_lossy().into_owned())
    }))
}

/// One of the locales (`pl_PL.UTF-8`) is enough: many people keep English messages (`LANG`) with the dates of their
/// country (`LC_TIME`).
fn central_european(mut locales: impl Iterator<Item = String>) -> bool {
    locales.any(|l| {
        let lang = l.split(['_', '.', '@']).next().unwrap_or_default();
        ["bs", "cs", "hr", "hu", "pl", "ro", "sk", "sl", "sq"].contains(&lang)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_locale_is_enough() {
        let uses = |l: &[&str]| central_european(l.iter().map(|s| s.to_string()));
        assert!(uses(&["en_US.UTF-8", "pl_PL.UTF-8"]));
        assert!(uses(&["cs"]));
        assert!(!uses(&["en_US.UTF-8", "C", "", "plx_XX"]));
    }
}
