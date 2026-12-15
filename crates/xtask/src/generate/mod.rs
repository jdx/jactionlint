//! The generators of the data tables, which `go generate` ran in v2: each fetches its data from GitHub and writes a
//! table of `jactionlint-data` or `jactionlint-expr`.

pub mod availability;
pub mod event_payloads;
pub mod popular_actions;
pub mod util;
pub mod webhook_events;

/// `cargo xtask generate [names...]`: runs the generators with their default output files, in the order of
/// `go generate` (popular-actions, event-payloads, webhook-events, availability).
pub fn all(names: &[String]) -> crate::Result {
    let all = ["popular-actions", "event-payloads", "webhook-events", "availability"];
    for n in names {
        if !all.contains(&n.as_str()) {
            return Err(crate::Error::Message(format!("unknown generator {n:?}: one of {}", all.join(", "))));
        }
    }
    for n in all {
        if !names.is_empty() && !names.iter().any(|x| x == n) {
            continue;
        }
        match n {
            "popular-actions" => popular_actions::generate_default()?,
            "event-payloads" => event_payloads::generate_default()?,
            "webhook-events" => webhook_events::generate_default()?,
            _ => availability::generate_default()?,
        }
    }
    Ok(())
}
