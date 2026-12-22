//! An explicit, per-decision reasoning preference. The provider decides
//! which levels a particular model or account can use.
use crate::{Adapter, Kind};
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use tokio::process::Command;

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
    Max,
}

impl Effort {
    pub fn levels(agent: &str) -> &'static [&'static str] {
        match agent {
            "codex" | "claude" => &["low", "medium", "high", "xhigh", "max"],
            _ => &[],
        }
    }

    pub fn parse(agent: &str, level: &str) -> Result<Self> {
        ensure!(
            Self::levels(agent).contains(&level),
            "unsupported reasoning effort for this agent"
        );
        Ok(serde_json::from_value(serde_json::Value::String(
            level.to_owned(),
        ))?)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
            Self::Xhigh => "xhigh",
            Self::Max => "max",
        }
    }

    pub(crate) fn apply(self, adapter: &Adapter, cmd: &mut Command) -> Result<()> {
        ensure!(
            Self::levels(&adapter.name).contains(&self.as_str()),
            "unsupported reasoning effort for this agent"
        );
        match adapter.kind {
            Kind::Codex => {
                cmd.arg("-c")
                    .arg(format!("model_reasoning_effort=\"{}\"", self.as_str()));
            }
            Kind::Claude => {
                // An inherited environment override otherwise wins over the reviewed flag.
                cmd.env_remove("CLAUDE_CODE_EFFORT_LEVEL")
                    .arg("--effort")
                    .arg(self.as_str());
            }
            Kind::Gemini | Kind::OpenCode => {
                anyhow::bail!("unsupported reasoning effort for this agent")
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn effort_is_typed_per_provider_and_per_request() -> Result<()> {
        for name in ["claude", "codex"] {
            let adapter = Adapter::named(name)?;
            for level in Effort::levels(name) {
                let effort = Effort::parse(name, level)?;
                assert_eq!(&effort.as_str(), level);
                let mut cmd = Command::new(name);
                effort.apply(&adapter, &mut cmd)?;
                let args: Vec<_> = cmd
                    .as_std()
                    .get_args()
                    .map(|s| s.to_str().unwrap())
                    .collect();
                if name == "claude" {
                    assert_eq!(args, ["--effort", *level]);
                    assert!(
                        cmd.as_std()
                            .get_envs()
                            .any(|(k, v)| k == "CLAUDE_CODE_EFFORT_LEVEL" && v.is_none())
                    );
                } else {
                    assert_eq!(args, ["-c", &format!("model_reasoning_effort=\"{level}\"")]);
                }
            }
        }
        for name in ["opencode", "gemini"] {
            assert!(
                Effort::High
                    .apply(&Adapter::named(name)?, &mut Command::new(name))
                    .is_err()
            );
        }
        for level in ["", "default", "high -c x", "--help", "HIGH", "high\n"] {
            assert!(Effort::parse("codex", level).is_err());
        }
        Ok(())
    }
}
