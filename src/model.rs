//! Local model choice is independent of the provider's accounting pool.
//! Nothing from the controller can set a delegated worker's model.
use super::{Adapter, Kind};
use anyhow::{Context, Result, ensure};
use std::{
    env, fs,
    io::Write,
    path::{Path, PathBuf},
};

pub const LOCAL_AGENTS: [&str; 4] = ["codex", "claude", "gemini", "opencode"];
pub const DELEGATES: [&str; 2] = ["codex", "claude"];

pub fn validate(agent: &str, model: &str) -> Result<()> {
    ensure!(
        (1..=160).contains(&model.len())
            && model.as_bytes()[0].is_ascii_alphanumeric()
            && model
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.:/+[]".contains(&b))
            && !model.contains("..")
            && !model.contains("//")
            && !model.ends_with('/'),
        "use a model ID without flags, whitespace or a URL"
    );
    if Adapter::named(agent)?.kind == Kind::OpenCode {
        ensure!(model.contains('/'), "OpenCode needs a provider/model ID");
    }
    Ok(())
}

fn file(home: &Path, agent: &str) -> Result<PathBuf> {
    ensure!(LOCAL_AGENTS.contains(&agent), "select a local agent");
    let path = home.join(format!("model-{agent}"));
    if let Ok(meta) = path.symlink_metadata() {
        ensure!(
            meta.is_file() && meta.len() <= 161,
            "invalid model preference file"
        );
    }
    Ok(path)
}

pub fn key(agent: &str) -> String {
    format!("SUNDANCER_{}_MODEL", agent.to_ascii_uppercase())
}

pub fn save(home: &Path, agent: &str, model: &str) -> Result<()> {
    let path = file(home, agent)?;
    if model != "default" {
        validate(agent, model)?;
    }
    let mut f = tempfile::NamedTempFile::new_in(home)?;
    writeln!(f, "{model}")?;
    f.persist(path)?;
    Ok(())
}

/// Local message selectors are `agent` or `agent:model`. A slash may be
/// part of an OpenCode model ID. Remote identifiers never accept overrides.
pub fn split(selector: &str) -> (&str, Option<&str>) {
    selector
        .split_once(':')
        .map_or((selector, None), |(a, m)| (a, Some(m)))
}

impl Adapter {
    pub fn selected(home: &Path, selector: &str) -> Result<Self> {
        let (name, id) = split(selector);
        let Some(id) = id else {
            return Self::configured(home, name);
        };
        let mut agent = Self::named(name)?;
        if id != "default" {
            validate(name, id)?;
            agent.model = Some(id.into());
        }
        Ok(agent)
    }

    pub fn configured(home: &Path, name: &str) -> Result<Self> {
        let mut adapter = Self::named(name)?;
        let selected = match env::var(key(name)) {
            Ok(s) => Some(s),
            Err(env::VarError::NotUnicode(_)) => anyhow::bail!("invalid model setting"),
            Err(env::VarError::NotPresent) => {
                let p = file(home, name)?;
                if p.try_exists()? {
                    Some(
                        fs::read_to_string(p)
                            .context("read model preference")?
                            .trim()
                            .into(),
                    )
                } else {
                    None
                }
            }
        };
        if let Some(model) = selected.filter(|s| s != "default") {
            validate(name, &model)?;
            adapter.model = Some(model);
        }
        Ok(adapter)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_cannot_supply_extra_arguments_or_paths() -> Result<()> {
        for bad in [
            "",
            "-c",
            "--help",
            "a b",
            "x\n",
            "a\u{202e}",
            "../file",
            "https://secret",
            "a//b",
        ] {
            assert!(validate("codex", bad).is_err());
        }
        assert!(validate("opencode", "model").is_err());
        for (agent, id) in [
            ("codex", "model-2.1"),
            ("claude", "sonnet[1m]"),
            ("gemini", "gemini-3"),
            ("opencode", "provider/org/model:latest"),
        ] {
            validate(agent, id)?;
            let tmp = tempfile::tempdir()?;
            save(tmp.path(), agent, id)?;
            let path = file(tmp.path(), agent)?;
            assert_eq!(fs::read_to_string(&path)?.trim(), id);
            save(tmp.path(), agent, "default")?;
            assert_eq!(fs::read_to_string(path)?.trim(), "default");
        }
        Ok(())
    }
}
