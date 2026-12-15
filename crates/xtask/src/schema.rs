//! `cargo xtask schema [--check] [DIR]`: writes the JSON Schemas of jactionlint to schema/ (or DIR), as
//! scripts/generate-config-schema did in v2, or checks that they are current.

use std::path::Path;

pub fn main(args: &[String]) -> crate::Result {
    let mut check = false;
    let mut dir = "schema".to_string();
    for a in args {
        match a.as_str() {
            "--check" | "-check" => check = true,
            a if !a.starts_with('-') => dir = a.to_string(),
            _ => return Err(crate::Error::Message("usage: cargo xtask schema [--check] [DIR]".into())),
        }
    }
    let files = [
        ("jactionlint-config.json", jactionlint_config::schema::config_schema()),
        ("jactionlint-output.json", jactionlint_config::schema::output_schema()),
        ("jactionlint-facts.json", jactionlint_data::facts::FACTS_SCHEMA.to_string()),
    ];
    let mut stale = false;
    for (name, data) in files {
        let path = Path::new(&dir).join(name);
        let current = crate::write_or_check(&path, &data, check)
            .map_err(|e| format!("could not {} {}: {e}", if check { "read" } else { "write" }, path.display()))?;
        if !current {
            eprintln!("{} is outdated. run `mise run schema` (cargo xtask schema) to regenerate it", path.display());
            stale = true;
        }
    }
    if stale { Err(crate::Error::Status(1)) } else { Ok(()) }
}
