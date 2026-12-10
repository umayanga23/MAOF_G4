//! User-editable restrictions, stored as `policy.json` next to the audit log.
//! No application is named in code: the allow/block lists are the user's.
use domain::prototype::ToolRisk;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Confirm {
    /// Ask before destructive actions only (close, kill, restart).
    Destructive,
    /// Ask before every action that changes something.
    Act,
    /// Never ask (only for trusted, unattended setups).
    Never,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(default)]
pub struct Policy {
    /// Master switch for desktop control.
    pub enabled: bool,
    /// When non-empty, only these apps may be targeted. Each entry matches
    /// (case-insensitively) part of a process name, executable path or window title.
    pub allowed_apps: Vec<String>,
    /// These apps may never be targeted (checked before `allowed_apps`).
    pub blocked_apps: Vec<String>,
    pub confirm: Confirm,
    pub max_calls_per_minute: u32,
    /// Refuse typing into or reading from password fields.
    pub protect_passwords: bool,
}
impl Default for Policy {
    fn default() -> Self {
        Self {
            enabled: true,
            allowed_apps: vec![],
            blocked_apps: vec![],
            confirm: Confirm::Destructive,
            max_calls_per_minute: 240,
            protect_passwords: true,
        }
    }
}
impl Policy {
    pub fn needs_confirmation(&self, risk: ToolRisk) -> bool {
        match self.confirm {
            Confirm::Never => false,
            Confirm::Destructive => risk == ToolRisk::Destructive,
            Confirm::Act => risk != ToolRisk::Observe,
        }
    }
    /// Is an app (described by any of its names) allowed as a target?
    pub fn allows(&self, names: &[&str]) -> Result<(), String> {
        fn hit<'a>(list: &'a [String], names: &[&str]) -> Option<&'a String> {
            list.iter().find(|p| {
                let p = p.trim().to_lowercase();
                !p.is_empty() && names.iter().any(|n| n.to_lowercase().contains(&p))
            })
        }
        let hit = |list: &'_ [String]| hit(list, names).cloned();
        if let Some(p) = hit(&self.blocked_apps) {
            return Err(format!("This app is blocked by the desktop policy ('{p}')."));
        }
        if !self.allowed_apps.is_empty() && hit(&self.allowed_apps).is_none() {
            return Err("This app is not on the desktop policy's allow list.".into());
        }
        Ok(())
    }
    pub fn load_or_create(path: &Path) -> Result<Self, String> {
        match std::fs::read(path) {
            Ok(bytes) => serde_json::from_slice(&bytes).map_err(|e| format!("policy.json is invalid: {e}")),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let p = Self::default();
                p.save(path)?;
                Ok(p)
            }
            Err(e) => Err(format!("Could not read policy.json: {e}")),
        }
    }
    pub fn save(&self, path: &Path) -> Result<(), String> {
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(self).unwrap()).map_err(|e| e.to_string())?;
        std::fs::rename(&tmp, path).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn lists_and_confirmation() {
        let mut p = Policy::default();
        assert!(p.allows(&["notepad.exe"]).is_ok());
        p.blocked_apps = vec!["regedit".into()];
        assert!(p.allows(&["C:\\Windows\\regedit.exe"]).is_err());
        p.allowed_apps = vec!["note".into()];
        assert!(p.allows(&["Notepad.exe"]).is_ok());
        assert!(p.allows(&["calc.exe"]).is_err());
        assert!(p.needs_confirmation(ToolRisk::Destructive) && !p.needs_confirmation(ToolRisk::Act));
        p.confirm = Confirm::Act;
        assert!(p.needs_confirmation(ToolRisk::Act) && !p.needs_confirmation(ToolRisk::Observe));
    }
}
