//! File masks: `*.jpg;*.png`, `?`, `*`, and `| exclusions` (e.g. `*.rs | test*`). Case-insensitive.

pub struct Mask {
    inc: Vec<Vec<char>>,
    exc: Vec<Vec<char>>,
}

fn tokens(s: &str, contains: bool) -> Vec<Vec<char>> {
    // only ';' separates patterns: a space is part of a name ("old file*" must not also select "file1")
    s.split(';')
        .map(str::trim)
        .filter(|t| !t.is_empty())
        .map(|t| {
            let t = t.to_lowercase();
            let has_wild = t.contains('*') || t.contains('?');
            if contains && !has_wild {
                format!("*{t}*").chars().collect()
            } else {
                t.chars().collect()
            }
        })
        .collect()
}

impl Mask {
    /// `contains`: a token without wildcards matches names that contain it (Total Commander search style).
    pub fn new(s: &str, contains: bool) -> Mask {
        let (inc, exc) = s.split_once('|').unwrap_or((s, ""));
        let mut inc = tokens(inc, contains);
        if inc.is_empty() {
            inc.push(vec!['*']);
        }
        Mask {
            inc,
            exc: tokens(exc, contains),
        }
    }
    pub fn matches(&self, name: &str) -> bool {
        let n: Vec<char> = name.to_lowercase().chars().collect();
        self.inc.iter().any(|p| wild(p, &n)) && !self.exc.iter().any(|p| wild(p, &n))
    }
}

fn wild(p: &[char], n: &[char]) -> bool {
    let (mut pi, mut ni, mut star, mut mark) = (0, 0, None, 0);
    while ni < n.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == n[ni]) {
            pi += 1;
            ni += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some(pi);
            mark = ni;
            pi += 1;
        } else if let Some(s) = star {
            pi = s + 1;
            mark += 1;
            ni = mark;
        } else {
            return false;
        }
    }
    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn masks() {
        let m = Mask::new("*.JPG; *.png", false);
        assert!(m.matches("a.jpg") && m.matches("B.PNG") && !m.matches("a.gif"));
        assert!(Mask::new("*", false).matches("anything"));
        assert!(Mask::new("", false).matches("x"));
        assert!(
            Mask::new("a?c*", false).matches("abcdef") && !Mask::new("a?c", false).matches("ac")
        );
        let m = Mask::new("*.rs | test*", false);
        assert!(m.matches("main.rs") && !m.matches("test_a.rs"));
        assert!(
            Mask::new("readme", true).matches("My README.md")
                && !Mask::new("readme", false).matches("README.md")
        );
    }

    /// Regression: spaces used to split patterns, so "old file*" also selected "file1" (and then e.g. deleted it).
    #[test]
    fn spaces_belong_to_the_pattern() {
        let m = Mask::new("old file*", false);
        assert!(m.matches("old file 1.txt"));
        assert!(!m.matches("file1") && !m.matches("old"));
        let m = Mask::new(" *.jpg ;  *.png ", false);
        assert!(m.matches("a.jpg") && m.matches("b.png"));
        let m = Mask::new("*.txt | old copy*", false);
        assert!(m.matches("notes.txt") && !m.matches("old copy of notes.txt"));
        assert!(Mask::new("my notes", true).matches("All my notes.md"));
        assert!(!Mask::new("my notes", true).matches("my.md"));
    }

    #[test]
    fn wildcards_edge_cases() {
        assert!(Mask::new("*", false).matches(".hidden"));
        assert!(
            Mask::new("*.*", false).matches("a.b") && !Mask::new("*.*", false).matches("noext")
        );
        assert!(Mask::new("??", false).matches("ab") && !Mask::new("??", false).matches("abc"));
        assert!(Mask::new("*a*a*", false).matches("banana"));
        assert!(
            Mask::new("ŻÓŁW*", false).matches("żółw.png"),
            "case-insensitive beyond ASCII"
        );
        assert!(!Mask::new("*.jpg", false).matches("a.jpg.bak"));
    }
}
