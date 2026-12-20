//! Safe read/write of the CLI's user settings (`~/.claude/settings.json`).
//!
//! The file is shared with the CLI itself, so this module never rewrites more
//! than it was asked to: unknown keys and their order are preserved, an invalid
//! file is never overwritten, and [`CliSettings::save`] re-reads the file and
//! applies only the keys changed through [`CliSettings::set`], so edits made by
//! the CLI in the meantime survive.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Map, Value};

/// Errors from loading or saving the settings file.
#[derive(Debug, thiserror::Error)]
pub enum CliSettingsError {
    #[error("cannot access {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
    #[error("{path} is not valid JSON: {source}")]
    Invalid {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("{path} does not contain a JSON object")]
    NotAnObject { path: PathBuf },
}

/// `~/.claude/settings.json`, if the home directory is known.
pub fn default_path() -> Option<PathBuf> {
    dirs::home_dir().map(|h| h.join(".claude").join("settings.json"))
}

/// Reads and parses `path`; a missing file is an empty object.
fn read_object(path: &Path) -> Result<Value, CliSettingsError> {
    let text = match fs::read_to_string(path) {
        Ok(t) => t,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Value::Object(Map::new())),
        Err(source) => {
            return Err(CliSettingsError::Io {
                path: path.to_owned(),
                source,
            });
        }
    };
    let value: Value = serde_json::from_str(&text).map_err(|source| CliSettingsError::Invalid {
        path: path.to_owned(),
        source,
    })?;
    if value.is_object() {
        Ok(value)
    } else {
        Err(CliSettingsError::NotAnObject {
            path: path.to_owned(),
        })
    }
}

/// Value at a dotted key (`"permissions.defaultMode"`).
fn get_path<'a>(root: &'a Value, key: &str) -> Option<&'a Value> {
    key.split('.').try_fold(root, |v, part| v.get(part))
}

/// Sets (`Some`) or removes (`None`) the value at a dotted key, creating
/// intermediate objects as needed.
fn set_path(root: &mut Value, key: &str, new: Option<Value>) {
    let parts: Vec<&str> = key.split('.').collect();
    let (last, parents) = parts.split_last().expect("split yields at least one part");
    let mut cur = root;
    for part in parents {
        if !cur.is_object() {
            if new.is_none() {
                return;
            }
            *cur = Value::Object(Map::new());
        }
        let map = cur.as_object_mut().expect("just ensured an object");
        cur = match new {
            Some(_) => map
                .entry((*part).to_owned())
                .or_insert_with(|| Value::Object(Map::new())),
            None => match map.get_mut(*part) {
                Some(v) => v,
                None => return,
            },
        };
    }
    match new {
        Some(v) => {
            if !cur.is_object() {
                *cur = Value::Object(Map::new());
            }
            cur.as_object_mut()
                .expect("just ensured an object")
                .insert((*last).to_owned(), v);
        }
        None => {
            if let Some(map) = cur.as_object_mut() {
                map.shift_remove(*last);
            }
        }
    }
}

/// An in-memory copy of the CLI settings file plus the keys changed on it.
#[derive(Debug, Clone)]
pub struct CliSettings {
    path: PathBuf,
    value: Value,
    /// Dotted keys changed since the load (or last save), in change order.
    modified: Vec<String>,
}

impl CliSettings {
    /// Loads `path`. A missing file is an empty object; invalid JSON is an
    /// error and the file is left untouched.
    pub fn load(path: impl Into<PathBuf>) -> Result<CliSettings, CliSettingsError> {
        let path = path.into();
        let value = read_object(&path)?;
        Ok(CliSettings {
            path,
            value,
            modified: Vec::new(),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn get(&self, key: &str) -> Option<&Value> {
        get_path(&self.value, key)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key)?.as_bool()
    }

    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.get(key)?.as_str()
    }

    /// Sets the value at a dotted key; `None` removes it.
    pub fn set(&mut self, key: &str, value: Option<Value>) {
        set_path(&mut self.value, key, value);
        if !self.modified.iter().any(|k| k == key) {
            self.modified.push(key.to_owned());
        }
    }

    /// Writes the changes. Re-reads the file first and applies only the keys
    /// changed here, so concurrent edits by the CLI are kept. The write is
    /// atomic (temp file in the same directory, then rename).
    pub fn save(&mut self) -> Result<(), CliSettingsError> {
        if self.modified.is_empty() {
            return Ok(());
        }
        let mut fresh = read_object(&self.path)?;
        for key in &self.modified {
            set_path(&mut fresh, key, get_path(&self.value, key).cloned());
        }
        let io_err = |source| CliSettingsError::Io {
            path: self.path.clone(),
            source,
        };
        let dir = self.path.parent().filter(|d| !d.as_os_str().is_empty());
        if let Some(dir) = dir {
            fs::create_dir_all(dir).map_err(io_err)?;
        }
        let mut text = serde_json::to_string_pretty(&fresh).expect("a Value always serializes");
        text.push('\n');
        let mut tmp_name = self.path.file_name().unwrap_or_default().to_owned();
        tmp_name.push(format!(".tmp{}", std::process::id()));
        let tmp = self.path.with_file_name(tmp_name);
        fs::write(&tmp, text).map_err(io_err)?;
        if let Err(e) = fs::rename(&tmp, &self.path) {
            let _ = fs::remove_file(&tmp);
            return Err(io_err(e));
        }
        self.value = fresh;
        self.modified.clear();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write(dir: &tempfile::TempDir, text: &str) -> PathBuf {
        let p = dir.path().join("settings.json");
        fs::write(&p, text).unwrap();
        p
    }

    #[test]
    fn keeps_unknown_keys_and_their_order() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(&dir, r#"{"zeta":1,"model":"opus","alpha":{"x":[1,2]}}"#);
        let mut s = CliSettings::load(&p).unwrap();
        s.set("model", Some(json!("sonnet")));
        s.save().unwrap();
        let text = fs::read_to_string(&p).unwrap();
        let keys: Vec<_> = serde_json::from_str::<Value>(&text)
            .unwrap()
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(keys, ["zeta", "model", "alpha"]);
        assert!(text.contains("  \"zeta\": 1"));
        let back = CliSettings::load(&p).unwrap();
        assert_eq!(back.get_str("model"), Some("sonnet"));
        assert_eq!(back.get("alpha"), Some(&json!({"x": [1, 2]})));
    }

    #[test]
    fn nested_keys_read_and_write() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(&dir, r#"{"permissions":{"allow":["Bash"]}}"#);
        let mut s = CliSettings::load(&p).unwrap();
        assert_eq!(s.get_str("permissions.defaultMode"), None);
        s.set("permissions.defaultMode", Some(json!("plan")));
        s.set("ui.compact", Some(json!(true)));
        s.save().unwrap();
        let back = CliSettings::load(&p).unwrap();
        assert_eq!(back.get_str("permissions.defaultMode"), Some("plan"));
        assert_eq!(back.get_bool("ui.compact"), Some(true));
        assert_eq!(back.get("permissions.allow"), Some(&json!(["Bash"])));
    }

    #[test]
    fn removes_keys() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(&dir, r#"{"a":1,"b":{"c":2,"d":3}}"#);
        let mut s = CliSettings::load(&p).unwrap();
        s.set("a", None);
        s.set("b.c", None);
        s.set("missing.deep", None);
        s.save().unwrap();
        let back = CliSettings::load(&p).unwrap();
        assert_eq!(back.get("a"), None);
        assert_eq!(back.get("b"), Some(&json!({"d": 3})));
        assert_eq!(back.get("missing"), None);
    }

    #[test]
    fn missing_file_is_empty_and_is_created() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path().join("sub").join("settings.json");
        let mut s = CliSettings::load(&p).unwrap();
        assert_eq!(s.get("anything"), None);
        s.set("theme", Some(json!("dark")));
        s.save().unwrap();
        assert_eq!(
            CliSettings::load(&p).unwrap().get_str("theme"),
            Some("dark")
        );
    }

    #[test]
    fn save_merges_external_changes() {
        let dir = tempfile::tempdir().unwrap();
        let p = write(&dir, r#"{"a":1,"b":2}"#);
        let mut s = CliSettings::load(&p).unwrap();
        s.set("a", Some(json!(10)));
        // The CLI edits the file between load and save.
        fs::write(&p, r#"{"a":1,"b":2,"c":3}"#).unwrap();
        s.save().unwrap();
        let back = CliSettings::load(&p).unwrap();
        assert_eq!(back.get("a"), Some(&json!(10)));
        assert_eq!(back.get("b"), Some(&json!(2)));
        assert_eq!(back.get("c"), Some(&json!(3)));
    }

    #[test]
    fn invalid_json_is_an_error_and_untouched() {
        let dir = tempfile::tempdir().unwrap();
        let bad = "{ not json";
        let p = write(&dir, bad);
        assert!(matches!(
            CliSettings::load(&p),
            Err(CliSettingsError::Invalid { .. })
        ));
        assert_eq!(fs::read_to_string(&p).unwrap(), bad);

        // The file turns invalid between load and save: save fails, file kept.
        fs::write(&p, "{}").unwrap();
        let mut s = CliSettings::load(&p).unwrap();
        s.set("a", Some(json!(1)));
        fs::write(&p, bad).unwrap();
        assert!(s.save().is_err());
        assert_eq!(fs::read_to_string(&p).unwrap(), bad);
    }
}
