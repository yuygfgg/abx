use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct BatchProject {
    pub title: String,
    pub default_trials: usize,
    pub groups: Vec<AudioPair>,
}

impl Default for BatchProject {
    fn default() -> Self {
        Self {
            title: "Untitled ABX Project".to_owned(),
            default_trials: 8,
            groups: Vec::new(),
        }
    }
}

impl BatchProject {
    pub fn validate(&self) -> Result<()> {
        if self.groups.is_empty() {
            bail!("project must contain at least one audio group");
        }

        if self.default_trials == 0 {
            bail!("default_trials must be greater than zero");
        }

        for (index, group) in self.groups.iter().enumerate() {
            if group.a.as_os_str().is_empty() {
                bail!("group {} has an empty A path", index + 1);
            }

            if group.b.as_os_str().is_empty() {
                bail!("group {} has an empty B path", index + 1);
            }

            if group.trials == Some(0) {
                bail!("group {} has zero trials", index + 1);
            }
        }

        Ok(())
    }

    fn resolve_relative_paths(&mut self, base: &Path) {
        for group in &mut self.groups {
            if group.a.is_relative() {
                group.a = base.join(&group.a);
            }

            if group.b.is_relative() {
                group.b = base.join(&group.b);
            }
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct AudioPair {
    pub name: String,
    pub a: PathBuf,
    pub b: PathBuf,
    pub trials: Option<usize>,
}

impl Default for AudioPair {
    fn default() -> Self {
        Self {
            name: "Untitled Group".to_owned(),
            a: PathBuf::new(),
            b: PathBuf::new(),
            trials: None,
        }
    }
}

impl AudioPair {
    pub fn resolved_trials(&self, default_trials: usize) -> usize {
        self.trials.unwrap_or(default_trials).max(1)
    }
}

pub fn load_project(path: impl AsRef<Path>) -> Result<BatchProject> {
    let path = path.as_ref();
    let raw = fs::read_to_string(path)
        .with_context(|| format!("failed to read project JSON: {}", path.display()))?;
    let mut project: BatchProject =
        serde_json::from_str(&raw).context("failed to parse project JSON")?;
    let base = path.parent().unwrap_or_else(|| Path::new("."));
    project.resolve_relative_paths(base);
    project.validate()?;

    Ok(project)
}

pub fn save_project(path: impl AsRef<Path>, project: &BatchProject) -> Result<()> {
    project.validate()?;
    let raw = serde_json::to_string_pretty(project).context("failed to serialize project JSON")?;
    fs::write(path.as_ref(), raw)
        .with_context(|| format!("failed to write project JSON: {}", path.as_ref().display()))
}
