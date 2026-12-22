// SPDX-License-Identifier: GPL-3.0-only

pub fn glob_matches(pattern: &str, text: &str) -> bool {
    let pat: Vec<char> = pattern.chars().collect();
    let txt: Vec<char> = text.chars().collect();

    let mut pi = 0;
    let mut ti = 0;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0;

    while ti < txt.len() {
        if pi < pat.len() && (pat[pi] == '?' || pat[pi] == txt[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < pat.len() && pat[pi] == '*' {
            star_pi = Some(pi);
            star_ti = ti;
            pi += 1;
        } else if let Some(sp) = star_pi {
            pi = sp + 1;
            star_ti += 1;
            ti = star_ti;
        } else {
            return false;
        }
    }

    while pi < pat.len() && pat[pi] == '*' {
        pi += 1;
    }

    pi == pat.len()
}

pub fn matches_any(patterns: &[String], event_type: &str) -> bool {
    patterns.is_empty() || patterns.iter().any(|p| glob_matches(p, event_type))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matches_globs() {
        assert!(glob_matches("*", "entry.started"));
        assert!(glob_matches("*", ""));
        assert!(glob_matches("entry.*", "entry.started"));
        assert!(glob_matches("entry.*", "entry.stopped"));
        assert!(!glob_matches("entry.*", "timer.tick"));
        assert!(glob_matches("ext.git.*", "ext.git.commit"));
        assert!(glob_matches("ext.git.*", "ext.git."));
        assert!(glob_matches("entry.?????", "entry.start"));
        assert!(!glob_matches("entry.?????", "entry.started"));
        assert!(glob_matches("a*b*c", "axxxbyyyc"));
        assert!(!glob_matches("a*b*c", "axxxbyyy"));
    }

    #[test]
    fn matches_any_handles_empty_as_wildcard() {
        assert!(matches_any(&[], "anything.here"));
        let patterns = vec!["entry.*".to_string(), "timer.tick".to_string()];
        assert!(matches_any(&patterns, "entry.started"));
        assert!(matches_any(&patterns, "timer.tick"));
        assert!(!matches_any(&patterns, "idle.detected"));
    }
}
