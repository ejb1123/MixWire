//! Optional per-user WirePlumber policy. Never restart audio services here.
use anyhow::{ensure, Context, Result};
use std::{fs, io::Write, path::PathBuf, process::Command};

type Files = [(PathBuf, &'static str); 3];
fn files() -> Result<Files> {
    let home = PathBuf::from(std::env::var_os("HOME").context("Missing home directory")?);
    let base = |key: &str, fallback: &str| {
        std::env::var_os(key)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(fallback))
    };
    let config = base("XDG_CONFIG_HOME", ".config");
    Ok([
        (
            base("XDG_DATA_HOME", ".local/share").join("wireplumber/scripts/voicemeter.lua"),
            include_str!("../wireplumber/voicemeter.lua"),
        ),
        (
            config.join("wireplumber/wireplumber.conf.d/90-voicemeter.conf"),
            include_str!("../wireplumber/90-voicemeter.conf"),
        ),
        (
            config.join("pipewire/pipewire.conf.d/90-voicemeter-pipewire.conf"),
            include_str!("../wireplumber/90-voicemeter-pipewire.conf"),
        ),
    ])
}

pub fn installed() -> bool {
    files().is_ok_and(|files| {
        files
            .iter()
            .all(|(path, text)| fs::read_to_string(path).is_ok_and(|s| s == *text))
    })
}

pub fn configure(install: bool) -> Result<()> {
    let files = files()?;
    if install {
        let output = Command::new("wireplumber")
            .arg("--version")
            .output()
            .context("WirePlumber unavailable")?;
        let version = String::from_utf8_lossy(&output.stdout);
        ensure!(
            version
                .lines()
                .any(|line| line.starts_with("Linked with libwireplumber 0.5.")
                    && line
                        .split('.')
                        .next_back()
                        .and_then(|v| v.parse::<u32>().ok())
                        .is_some_and(|v| v >= 19)),
            "Requires WirePlumber 0.5.19 or later in the 0.5 series"
        );
        let runtime = std::env::var_os("XDG_RUNTIME_DIR").context("Missing XDG_RUNTIME_DIR")?;
        ensure!(
            PathBuf::from(runtime).join("pipewire-0-manager").exists(),
            "Missing PipeWire manager socket"
        );
    }
    write_files(&files, install)
}

fn write_files(files: &Files, install: bool) -> Result<()> {
    for (path, text) in files {
        if path.try_exists()? {
            ensure!(
                fs::read_to_string(path)? == *text,
                "Existing file differs. Leaving {} untouched",
                path.display()
            );
        }
    }
    if !install {
        for (path, _) in files.iter().rev() {
            if path.try_exists()? {
                fs::remove_file(path)?;
            }
        }
        return Ok(());
    }
    let mut created = Vec::new();
    let result = (|| -> Result<()> {
        for (path, text) in files {
            if path.try_exists()? {
                continue;
            }
            fs::create_dir_all(path.parent().unwrap())?;
            let mut f = fs::File::create_new(path)?;
            created.push(path);
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
        }
        Ok(())
    })();
    if result.is_err() {
        for path in created.into_iter().rev() {
            let _ = fs::remove_file(path);
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn respects_existing_policy_files() {
        let dir = std::env::temp_dir().join(format!("vm-policy-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let paths = [
            (dir.join("a"), "one"),
            (dir.join("b"), "two"),
            (dir.join("c"), "three"),
        ];
        write_files(&paths, true).unwrap();
        fs::write(dir.join("b"), "local").unwrap();
        assert!(write_files(&paths, true).is_err());
        assert!(write_files(&paths, false).is_err());
        assert_eq!(fs::read_to_string(dir.join("b")).unwrap(), "local");
        fs::write(dir.join("b"), "two").unwrap();
        write_files(&paths, false).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
