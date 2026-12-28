// SPDX-License-Identifier: BSD-3-Clause

use anyhow::{Context, Result, bail};
use std::process::Command;
use std::str;

/// Shared GRUB environment path used by default helpers
static GRUB_PATH: &str = "/boot/grub2/grubenv";

/// fetches boot_counter value, none if not set
pub fn get_boot_counter() -> Result<Option<i32>> {
    get_boot_counter_at(GRUB_PATH)
}

fn get_boot_counter_at(grub_path: &str) -> Result<Option<i32>> {
    let grub_vars = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("list")
        .output()?;
    let grub_vars = str::from_utf8(&grub_vars.stdout[..])?;
    for var in grub_vars.lines() {
        let (k, v) = if let Some(kv) = var.split_once('=') {
            kv
        } else {
            continue;
        };
        if k != "boot_counter" {
            continue;
        }

        return match v.parse::<i32>() {
            Ok(n) => Ok(Some(n)),
            Err(_) => Err(anyhow::anyhow!("boot_counter has invalid value: {}", v)),
        };
    }
    Ok(None)
}

/// sets grub variable boot_counter if not set
pub fn set_boot_counter(reboot_count: u16) -> Result<()> {
    set_boot_counter_at(reboot_count, GRUB_PATH)
}

fn set_boot_counter_at(reboot_count: u16, grub_path: &str) -> Result<()> {
    match get_boot_counter_at(grub_path) {
        Ok(Some(i)) => {
            bail!("already set boot_counter={i}");
        }
        Ok(None) => {
            log::info!("boot_counter does not exists");
        }
        Err(_) => {
            // Counter exists but has invalid value - overwrite it
            log::warn!("boot_counter exists with invalid value - overwriting");
        }
    }

    log::info!("setting boot counter");
    set_grub_var("boot_counter", reboot_count, grub_path)?;
    Ok(())
}
/// sets grub variable boot_success
pub fn set_boot_status(success: bool) -> Result<()> {
    set_boot_status_at(success, GRUB_PATH)
}

fn set_boot_status_at(success: bool, grub_path: &str) -> Result<()> {
    if success {
        set_grub_var("boot_success", 1, grub_path)?;
        unset_boot_counter_at(grub_path)?;
        return Ok(());
    }
    set_grub_var("boot_success", 0, grub_path)
}

/// unset boot_counter
pub fn unset_boot_counter() -> Result<()> {
    unset_boot_counter_at(GRUB_PATH)
}

fn unset_boot_counter_at(grub_path: &str) -> Result<()> {
    unset_grub_var("boot_counter", grub_path)
}

/// Starts counting boots of the default deployment, replacing any leftover counter
pub fn start_boot_count(max_boots: u16) -> Result<()> {
    start_boot_count_at(max_boots, GRUB_PATH)
}

fn start_boot_count_at(max_boots: u16, grub_path: &str) -> Result<()> {
    // At a counter of 0 GRUB would skip the default deployment.
    set_grub_var("boot_counter", max_boots.max(1), grub_path)?;
    set_boot_status_at(false, grub_path)
}

/// Marks the count as used up, so that GRUB boots the second entry
pub fn exhaust_boot_count() -> Result<()> {
    exhaust_boot_count_at(GRUB_PATH)
}

fn exhaust_boot_count_at(grub_path: &str) -> Result<()> {
    set_grub_var("boot_counter", 0, grub_path)
}

/// Clears what was stored for an update: boot_counter, fallback and the deployment ID
pub fn clear_update_vars() -> Result<()> {
    clear_update_vars_at(GRUB_PATH)
}

fn clear_update_vars_at(grub_path: &str) -> Result<()> {
    unset_boot_counter_at(grub_path)?;
    unset_fallback_at(grub_path)?;
    // Last, because the next boot recognizes an interrupted clearing by the ID.
    unset_next_deployment_id_at(grub_path)
}

/// sets fallback=1 for GRUB-level kernel fallback protection
pub fn set_fallback() -> Result<()> {
    set_fallback_at(GRUB_PATH)
}

fn set_fallback_at(grub_path: &str) -> Result<()> {
    set_grub_var("fallback", 1, grub_path)
}

/// unsets the fallback grub variable
pub fn unset_fallback() -> Result<()> {
    unset_fallback_at(GRUB_PATH)
}

fn unset_fallback_at(grub_path: &str) -> Result<()> {
    unset_grub_var("fallback", grub_path)
}

/// gets fallback value, returns true if set to 1
pub fn get_fallback() -> Result<bool> {
    get_fallback_at(GRUB_PATH)
}

fn get_fallback_at(grub_path: &str) -> Result<bool> {
    get_grub_bool_var("fallback", grub_path)
}

/// sets greenboot_next_deployment_id to the given deployment ID string
pub fn set_next_deployment_id(id: &str) -> Result<()> {
    set_next_deployment_id_at(id, GRUB_PATH)
}

fn set_next_deployment_id_at(id: &str, grub_path: &str) -> Result<()> {
    set_grub_str_var("greenboot_next_deployment_id", id, grub_path)
}

/// unsets greenboot_next_deployment_id
pub fn unset_next_deployment_id() -> Result<()> {
    unset_next_deployment_id_at(GRUB_PATH)
}

fn unset_next_deployment_id_at(grub_path: &str) -> Result<()> {
    unset_grub_var("greenboot_next_deployment_id", grub_path)
}

/// returns the stored deployment ID, or None if not set
pub fn get_next_deployment_id() -> Result<Option<String>> {
    get_next_deployment_id_at(GRUB_PATH)
}

fn get_next_deployment_id_at(grub_path: &str) -> Result<Option<String>> {
    get_grub_str_var("greenboot_next_deployment_id", grub_path)
}

/// Checks for the legacy greenboot_rollback_trigger variable (≤ v0.16.4).
/// Returns true if set to "1", false otherwise.
/// All released greenboot versions up to and including v0.16.4 wrote
/// greenboot_rollback_trigger=1; main switched to greenboot_next_deployment_id
/// in 9db9a1b (unreleased at time of writing).
pub fn get_rollback_trigger() -> Result<bool> {
    get_rollback_trigger_at(GRUB_PATH)
}

fn get_rollback_trigger_at(grub_path: &str) -> Result<bool> {
    get_grub_bool_var("greenboot_rollback_trigger", grub_path)
}

/// unsets greenboot_rollback_trigger
pub fn unset_rollback_trigger() -> Result<()> {
    unset_rollback_trigger_at(GRUB_PATH)
}

fn unset_rollback_trigger_at(grub_path: &str) -> Result<()> {
    unset_grub_var("greenboot_rollback_trigger", grub_path)
}

fn get_grub_bool_var(key: &str, grub_path: &str) -> Result<bool> {
    let grub_vars = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("list")
        .output()
        .context(format!("Unable to list grubenv variables for key: {key}"))?;

    if !grub_vars.status.success() {
        bail!(
            "grub2-editenv failed to list variables: {}",
            String::from_utf8_lossy(&grub_vars.stderr)
        );
    }

    let prefix = format!("{key}=");
    let output = String::from_utf8_lossy(&grub_vars.stdout);
    for line in output.lines() {
        if let Some(value) = line.strip_prefix(&prefix) {
            return Ok(value == "1");
        }
    }
    Ok(false)
}

fn unset_grub_var(key: &str, grub_path: &str) -> Result<()> {
    let grub_result = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("unset")
        .arg(key)
        .status()
        .context(format!("Unable to unset grubenv key: {key}"))?;

    if !grub_result.success() {
        bail!("Failed to unset grubenv key: {key}");
    }

    log::info!("Clear grubenv: {key}");
    Ok(())
}

fn set_grub_var(key: &str, val: u16, grub_path: &str) -> Result<()> {
    // Execute GRUB command and capture result
    let grub_result = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("set")
        .arg(format!("{key}={val}"))
        .status()
        .context("Unable to set grubenv")?;

    if !grub_result.success() {
        bail!("Failed to set grubenv key: {key}");
    }

    log::info!("Set grubenv: {key}={val}");
    Ok(())
}

fn set_grub_str_var(key: &str, val: &str, grub_path: &str) -> Result<()> {
    let grub_result = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("set")
        .arg(format!("{key}={val}"))
        .status()
        .context("Unable to set grubenv")?;

    if !grub_result.success() {
        bail!("Failed to set grubenv key: {key}");
    }

    log::info!("Set grubenv: {key}={val}");
    Ok(())
}

fn get_grub_str_var(key: &str, grub_path: &str) -> Result<Option<String>> {
    let grub_vars = Command::new("grub2-editenv")
        .arg(grub_path)
        .arg("list")
        .output()
        .context(format!("Unable to list grubenv variables for key: {key}"))?;

    if !grub_vars.status.success() {
        bail!(
            "grub2-editenv failed to list variables: {}",
            String::from_utf8_lossy(&grub_vars.stderr)
        );
    }

    let prefix = format!("{key}=");
    let output = String::from_utf8_lossy(&grub_vars.stdout);
    for line in output.lines() {
        if let Some(value) = line.strip_prefix(&prefix) {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return Ok(None);
            }
            return Ok(Some(trimmed.to_string()));
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::{
        clear_update_vars_at, exhaust_boot_count_at, get_boot_counter_at, get_fallback_at,
        get_next_deployment_id_at, get_rollback_trigger_at, set_boot_counter_at, set_fallback_at,
        set_next_deployment_id_at, start_boot_count_at, unset_boot_counter_at, unset_fallback_at,
        unset_next_deployment_id_at, unset_rollback_trigger_at,
    };
    use anyhow::Context;
    use std::fs;
    use std::process::Command;
    use tempfile::TempDir;
    use tempfile::tempdir;

    fn setup_test_paths() -> (TempDir, String) {
        let temp_dir = tempdir().unwrap();
        let temp_grubenv = temp_dir.path().join("grubenv");
        fs::copy("testing_assets/grubenv", &temp_grubenv).unwrap();
        (temp_dir, temp_grubenv.to_str().unwrap().to_string())
    }

    fn editenv(grubenv: &str, args: &[&str]) -> Vec<String> {
        let output = Command::new("grub2-editenv")
            .arg(grubenv)
            .args(args)
            .output()
            .unwrap();
        assert!(output.status.success(), "{output:?}");
        let stdout = String::from_utf8(output.stdout).unwrap();
        stdout.lines().map(str::to_string).collect()
    }

    fn assert_has(vars: &[String], line: &str) {
        assert!(vars.iter().any(|var| var == line), "no {line} in {vars:?}");
    }

    #[test]
    fn start_boot_count_replaces_leftovers() {
        let (_temp_dir, grubenv) = setup_test_paths();
        editenv(&grubenv, &["set", "boot_counter=0", "boot_success=1"]);
        start_boot_count_at(3, &grubenv).unwrap();
        let vars = editenv(&grubenv, &["list"]);
        assert_has(&vars, "boot_counter=3");
        assert_has(&vars, "boot_success=0");
    }

    #[test]
    fn start_boot_count_allows_at_least_one_boot() {
        let (_temp_dir, grubenv) = setup_test_paths();
        editenv(&grubenv, &["set", "boot_counter=0", "boot_success=1"]);
        start_boot_count_at(0, &grubenv).unwrap();
        let vars = editenv(&grubenv, &["list"]);
        assert_has(&vars, "boot_counter=1");
        assert_has(&vars, "boot_success=0");
    }

    #[test]
    fn exhaust_boot_count_zeroes_the_counter() {
        let (_temp_dir, grubenv) = setup_test_paths();
        editenv(&grubenv, &["set", "boot_counter=3"]);
        exhaust_boot_count_at(&grubenv).unwrap();
        assert_has(&editenv(&grubenv, &["list"]), "boot_counter=0");
    }

    #[test]
    fn clear_update_vars_keeps_boot_success() {
        let (_temp_dir, grubenv) = setup_test_paths();
        editenv(
            &grubenv,
            &[
                "set",
                "boot_success=1",
                "boot_counter=3",
                "fallback=1",
                "greenboot_next_deployment_id=sha256:abc123def456",
            ],
        );
        clear_update_vars_at(&grubenv).unwrap();
        let vars = editenv(&grubenv, &["list"]);
        for key in [
            "boot_counter=",
            "fallback=",
            "greenboot_next_deployment_id=",
        ] {
            assert!(
                !vars.iter().any(|var| var.starts_with(key)),
                "{key} in {vars:?}"
            );
        }
        assert_has(&vars, "boot_success=1");
    }

    #[test]
    fn test_boot_counter_set() {
        let (_temp_dir, grubenv) = setup_test_paths();
        set_boot_counter_at(10, &grubenv).unwrap();
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(10));
    }

    #[test]
    fn test_boot_counter_re_set() {
        let (_temp_dir, grubenv) = setup_test_paths();
        let _ = Command::new("grub2-editenv")
            .arg(&grubenv)
            .arg("set")
            .arg("boot_counter=99")
            .status()
            .context("Cannot create grub variable boot_counter");
        set_boot_counter_at(20, &grubenv).ok();
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(99));
    }

    #[test]
    fn test_boot_counter_having_invalid_value() {
        let (_temp_dir, grubenv) = setup_test_paths();
        let _ = Command::new("grub2-editenv")
            .arg(&grubenv)
            .arg("set")
            .arg("boot_counter=foo")
            .status()
            .context("Cannot create grub variable boot_counter");
        set_boot_counter_at(13, &grubenv).unwrap();
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(13));
    }

    #[test]
    fn test_unset_boot_counter() {
        let (_temp_dir, grubenv) = setup_test_paths();
        let _ = Command::new("grub2-editenv")
            .arg(&grubenv)
            .arg("set")
            .arg("boot_counter=199")
            .status()
            .context("Cannot create grub variable boot_counter");
        unset_boot_counter_at(&grubenv).unwrap();
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), None);
    }

    #[test]
    fn test_get_boot_counter() {
        let (_temp_dir, grubenv) = setup_test_paths();
        let _ = Command::new("grub2-editenv")
            .arg(&grubenv)
            .arg("set")
            .arg("boot_counter=99")
            .status()
            .context("Cannot create grub variable boot_counter");
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(99));
    }

    #[test]
    fn test_next_deployment_id_set_and_get() {
        let (_temp_dir, grubenv) = setup_test_paths();

        assert_eq!(get_next_deployment_id_at(&grubenv).unwrap(), None);

        let id = "sha256:abc123def456";
        set_next_deployment_id_at(id, &grubenv).unwrap();
        assert_eq!(
            get_next_deployment_id_at(&grubenv).unwrap(),
            Some(id.to_string())
        );
    }

    #[test]
    fn test_next_deployment_id_unset() {
        let (_temp_dir, grubenv) = setup_test_paths();

        let id = "sha256:abc123def456";
        set_next_deployment_id_at(id, &grubenv).unwrap();
        assert!(get_next_deployment_id_at(&grubenv).unwrap().is_some());

        unset_next_deployment_id_at(&grubenv).unwrap();
        assert_eq!(get_next_deployment_id_at(&grubenv).unwrap(), None);
    }

    #[test]
    fn test_next_deployment_id_coexists_with_boot_counter() {
        let (_temp_dir, grubenv) = setup_test_paths();

        let id = "sha256:abc123def456";
        set_boot_counter_at(3, &grubenv).unwrap();
        set_next_deployment_id_at(id, &grubenv).unwrap();

        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(3));
        assert_eq!(
            get_next_deployment_id_at(&grubenv).unwrap(),
            Some(id.to_string())
        );

        unset_next_deployment_id_at(&grubenv).unwrap();
        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(3));
        assert_eq!(get_next_deployment_id_at(&grubenv).unwrap(), None);
    }

    #[test]
    fn test_next_deployment_id_coexists_with_fallback() {
        let (_temp_dir, grubenv) = setup_test_paths();

        let id = "sha256:abc123def456";
        set_next_deployment_id_at(id, &grubenv).unwrap();
        set_fallback_at(&grubenv).unwrap();

        assert_eq!(
            get_next_deployment_id_at(&grubenv).unwrap(),
            Some(id.to_string())
        );
        assert!(get_fallback_at(&grubenv).unwrap());

        unset_next_deployment_id_at(&grubenv).unwrap();
        assert_eq!(get_next_deployment_id_at(&grubenv).unwrap(), None);
        assert!(get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_fallback_set_and_get() {
        let (_temp_dir, grubenv) = setup_test_paths();

        assert!(!get_fallback_at(&grubenv).unwrap());

        set_fallback_at(&grubenv).unwrap();
        assert!(get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_fallback_unset() {
        let (_temp_dir, grubenv) = setup_test_paths();

        set_fallback_at(&grubenv).unwrap();
        assert!(get_fallback_at(&grubenv).unwrap());

        unset_fallback_at(&grubenv).unwrap();
        assert!(!get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_fallback_unset_when_not_set() {
        let (_temp_dir, grubenv) = setup_test_paths();

        unset_fallback_at(&grubenv).unwrap();
        assert!(!get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_fallback_coexists_with_boot_counter() {
        let (_temp_dir, grubenv) = setup_test_paths();

        set_boot_counter_at(3, &grubenv).unwrap();
        set_fallback_at(&grubenv).unwrap();

        assert_eq!(get_boot_counter_at(&grubenv).unwrap(), Some(3));
        assert!(get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_fallback_independent_of_deployment_id() {
        let (_temp_dir, grubenv) = setup_test_paths();

        let id = "sha256:abc123def456";
        set_next_deployment_id_at(id, &grubenv).unwrap();
        set_fallback_at(&grubenv).unwrap();

        unset_next_deployment_id_at(&grubenv).unwrap();
        assert_eq!(get_next_deployment_id_at(&grubenv).unwrap(), None);
        assert!(get_fallback_at(&grubenv).unwrap());

        unset_fallback_at(&grubenv).unwrap();
        assert!(!get_fallback_at(&grubenv).unwrap());
    }

    #[test]
    fn test_legacy_rollback_trigger() {
        let (_temp_dir, grubenv) = setup_test_paths();

        // Legacy (≤ v0.16.4): greenboot_rollback_trigger=1
        // New (post-v0.16.4, 9db9a1b): greenboot_next_deployment_id=<checksum>

        // Default: not set, returns false
        assert!(!get_rollback_trigger_at(&grubenv).unwrap());

        // When set to 1, returns true (backward compatibility with v0.16.2)
        let _ = Command::new("grub2-editenv")
            .arg(&grubenv)
            .arg("set")
            .arg("greenboot_rollback_trigger=1")
            .status()
            .context("Cannot create grub variable greenboot_rollback_trigger");

        assert!(get_rollback_trigger_at(&grubenv).unwrap());

        // Can coexist with new trigger (upgrade scenario: released greenboot sets legacy, new checks both)
        let id = "sha256:abc123def456";
        set_next_deployment_id_at(id, &grubenv).unwrap();

        assert!(get_rollback_trigger_at(&grubenv).unwrap());
        assert_eq!(
            get_next_deployment_id_at(&grubenv).unwrap(),
            Some(id.to_string())
        );

        // Test unsetting the legacy trigger
        unset_rollback_trigger_at(&grubenv).unwrap();
        assert!(!get_rollback_trigger_at(&grubenv).unwrap());

        // Verify new trigger is still set after unsetting legacy trigger
        assert_eq!(
            get_next_deployment_id_at(&grubenv).unwrap(),
            Some(id.to_string())
        );
    }
}
