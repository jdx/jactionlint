//! Slash-separated paths handled like Go's `path` package (and `path/filepath` on Unix), so that the paths of the call
//! graph are the ones of v2. jactionlint-config has the same helpers for the linter; this crate comes before it in the
//! order of the dependencies, so it keeps the few it needs.

/// `path.Clean`.
pub(crate) fn clean(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let rooted = p.starts_with('/');
    let mut parts: Vec<&str> = Vec::new();
    for seg in p.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if parts.last().is_some_and(|l| *l != "..") {
                    parts.pop();
                } else if !rooted {
                    parts.push("..");
                }
            }
            s => parts.push(s),
        }
    }
    let joined = parts.join("/");
    match (rooted, joined.is_empty()) {
        (true, _) => format!("/{joined}"),
        (false, true) => ".".to_string(),
        (false, false) => joined,
    }
}

/// `path.Join`: the non-empty elements joined with `/` and cleaned. "" when all are empty.
pub(crate) fn join(elems: &[&str]) -> String {
    let parts: Vec<&str> = elems.iter().copied().filter(|e| !e.is_empty()).collect();
    if parts.is_empty() {
        return String::new();
    }
    clean(&parts.join("/"))
}

/// `path.Dir`.
pub(crate) fn dir(p: &str) -> String {
    let i = p.rfind('/').map(|i| i + 1).unwrap_or(0);
    clean(&p[..i])
}

/// `path.Base`.
pub(crate) fn base(p: &str) -> String {
    if p.is_empty() {
        return ".".to_string();
    }
    let p = p.trim_end_matches('/');
    if p.is_empty() {
        return "/".to_string();
    }
    match p.rfind('/') {
        Some(i) => p[i + 1..].to_string(),
        None => p.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn like_go() {
        assert_eq!(clean("./a/../b/"), "b");
        assert_eq!(clean("../a"), "../a");
        assert_eq!(clean("/../a"), "/a");
        assert_eq!(join(&["/r", ".github", "workflows"]), "/r/.github/workflows");
        assert_eq!(join(&[".", "a/action.yml"]), "a/action.yml");
        assert_eq!(dir("action.yml"), ".");
        assert_eq!(dir("a/b/action.yml"), "a/b");
        assert_eq!(base("a/action.yml/"), "action.yml");
        assert_eq!(base(""), ".");
        assert_eq!(base("///"), "/");
    }
}
