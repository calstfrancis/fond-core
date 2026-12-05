//! Settings files: read leniently, written atomically with the previous copy kept as `.bak`.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path
        .file_name()
        .map(|n| n.to_os_string())
        .unwrap_or_default();
    name.push(suffix);
    path.with_file_name(name)
}

/// Write via a temp file in the same directory, fsync, then rename over `path`, keeping the
/// previous contents as `<name>.bak`. A crash or full disk leaves either the old or the new file.
pub(crate) fn write_atomic(path: &Path, contents: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        fs::create_dir_all(dir)?;
    }
    static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let tmp = sibling(
        path,
        &format!(
            ".tmp-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ),
    );
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(contents)?;
        f.sync_all()?;
    }
    if path.exists() {
        let _ = fs::copy(path, sibling(path, ".bak"));
    }
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Parse a settings file one field at a time: a field of the wrong type is left at its default
/// instead of discarding every other setting. `None` only when the text is not a JSON object.
pub(crate) fn lenient<T>(text: &str) -> Option<T>
where
    T: serde::de::DeserializeOwned + serde::Serialize + Default,
{
    let given: serde_json::Value = serde_json::from_str(text).ok()?;
    let given = given.as_object()?;
    let mut merged = serde_json::to_value(T::default()).ok()?;
    for (key, value) in given {
        let mut trial = merged.clone();
        if let Some(object) = trial.as_object_mut() {
            object.insert(key.clone(), value.clone());
        }
        if serde_json::from_value::<T>(trial.clone()).is_ok() {
            merged = trial;
        }
    }
    serde_json::from_value(merged).ok()
}

/// The settings in `path`, falling back to its `.bak`, then to the defaults.
pub(crate) fn load<T>(path: &Path) -> T
where
    T: serde::de::DeserializeOwned + serde::Serialize + Default,
{
    [path.to_path_buf(), sibling(path, ".bak")]
        .iter()
        .find_map(|p| fs::read_to_string(p).ok().and_then(|t| lenient(&t)))
        .unwrap_or_default()
}

pub(crate) fn save<T: serde::Serialize>(path: &Path, value: &T) {
    if let Ok(json) = serde_json::to_string_pretty(value) {
        let _ = write_atomic(path, json.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(serde::Serialize, serde::Deserialize, Default, PartialEq, Debug)]
    #[serde(default)]
    struct S {
        a: u32,
        b: String,
    }

    #[test]
    fn a_bad_field_keeps_the_rest() {
        let s: S = lenient(r#"{"a": "nope", "b": "kept"}"#).unwrap();
        assert_eq!(
            s,
            S {
                a: 0,
                b: "kept".into()
            }
        );
    }

    #[test]
    fn a_damaged_file_falls_back_to_its_backup() {
        let dir = std::env::temp_dir().join(format!("fond-print-store-{}", std::process::id()));
        let path = dir.join("s.json");
        save(
            &path,
            &S {
                a: 1,
                b: "one".into(),
            },
        );
        save(
            &path,
            &S {
                a: 2,
                b: "two".into(),
            },
        );
        fs::write(&path, "not json").unwrap();
        let s: S = load(&path);
        assert_eq!(s.a, 1);
        let _ = fs::remove_dir_all(&dir);
    }
}
