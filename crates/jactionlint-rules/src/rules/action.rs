//! The port of rule_action.go: the `uses:` of steps, the inputs of popular and local actions, and the metadata of
//! local actions.

/// `isURLUses`: the value of `uses:` starts like the URL of a repository.
pub fn is_url_uses(spec: &str) -> bool {
    spec.starts_with("https://") || spec.starts_with("http://")
}

/// `repoOfURLUses`: the `{owner}/{repo}[/{path}]@{ref}` of a `uses:` written as the URL of a repository, which the
/// rules that look at the repository of an action read instead (forbidden-uses, required-actions). A value which is
/// not a URL is returned as it is.
pub fn repo_of_url_uses(spec: &str) -> &str {
    if !is_url_uses(spec) {
        return spec;
    }
    let rest = &spec[spec.find("://").map_or(0, |i| i + 3)..];
    match rest.split_once('/') {
        Some((_, repo)) => repo,
        None => spec,
    }
}
