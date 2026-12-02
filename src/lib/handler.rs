// SPDX-License-Identifier: BSD-3-Clause

use anyhow::{Context, Result, anyhow, bail};
use serde_json::Value;
use std::path::Path;
use std::process::Command;
use std::str;

use crate::grub::get_boot_counter;

/// Detects if the system is managed by bootc or is a rpm-ostree system.
/// First checks for `/run/ostree-booted`, then inspects `status.booted.image`
/// from `bootc status --booted --json` to distinguish between the two.
pub fn detect_os_deployment() -> Option<&'static str> {
    if !Path::new("/run/ostree-booted").exists() {
        log::info!("'/run/ostree-booted' not found, not an ostree-based system");
        return None;
    }

    let output = match Command::new("bootc")
        .args(["status", "--booted", "--json"])
        .output()
    {
        Ok(output) => output,
        Err(_) => return None,
    };

    if !output.status.success() {
        log::error!("'bootc status --booted --json' exited with non-zero status");
        return None;
    }

    let json: Value = match serde_json::from_slice::<Value>(&output.stdout) {
        Ok(json) => json,
        Err(_) => {
            log::error!("Failed to parse JSON from 'bootc status --booted --json'");
            return None;
        }
    };

    if let Some(image_type) = json
        .get("status")
        .and_then(|s| s.get("booted"))
        .and_then(|b| b.get("image"))
        .filter(|v| !v.is_null())
    {
        log::info!("System detected as bootc (status.booted.image: {image_type})");
        Some("bootc")
    } else {
        log::info!("System detected as rpm-ostree (status.booted.image is null or absent)");
        Some("rpm-ostree")
    }
}

/// Returns the deployment ID of the currently booted deployment, or None
/// if not on an ostree-based system or if the query fails.
pub fn get_booted_deployment_id() -> Option<String> {
    match detect_os_deployment() {
        Some("bootc") => get_bootc_deployment_id("booted"),
        Some("rpm-ostree") => get_rpm_ostree_deployment_id("booted"),
        _ => None,
    }
}

/// Returns the deployment ID of the staged (pending) deployment, or None
/// if not on an ostree-based system or if no deployment is staged.
pub fn get_staged_deployment_id() -> Option<String> {
    match detect_os_deployment() {
        Some("bootc") => get_bootc_deployment_id("staged"),
        Some("rpm-ostree") => get_rpm_ostree_deployment_id("staged"),
        _ => None,
    }
}

/// Returns whether the booted deployment is the default (first in boot order).
/// Returns an error if the deployment manager is unknown or its status can't be read.
pub fn is_booted_default() -> Result<bool> {
    match detect_os_deployment() {
        Some("bootc") => is_booted_default_bootc(),
        Some("rpm-ostree") => is_booted_default_rpm_ostree(),
        _ => bail!("Cannot determine deployment order: not a bootc or rpm-ostree system"),
    }
}

/// bootc sets `status.rollbackQueued` when the rollback deployment sorts ahead of
/// the booted one, i.e. the booted deployment is not the default.
fn is_booted_default_bootc() -> Result<bool> {
    let output = Command::new("bootc")
        .args(["status", "--json"])
        .output()
        .context("Failed to execute 'bootc status --json'")?;
    if !output.status.success() {
        bail!(
            "'bootc status --json' failed with status: {}",
            output.status
        );
    }
    let json: Value = serde_json::from_slice(&output.stdout)
        .context("Failed to parse JSON from 'bootc status --json'")?;
    parse_bootc_booted_is_default(&json)
}

fn parse_bootc_booted_is_default(json: &Value) -> Result<bool> {
    let status = json
        .get("status")
        .ok_or_else(|| anyhow!("'bootc status --json' has no 'status' field"))?;
    if status.get("booted").is_none_or(Value::is_null) {
        bail!("'bootc status --json' reports no booted deployment");
    }
    let rollback_queued = status
        .get("rollbackQueued")
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("'bootc status --json' has no boolean 'rollbackQueued' field"))?;
    Ok(!rollback_queued)
}

/// rpm-ostree lists deployments in boot order; a staged deployment, if any, is
/// listed first but is not bootable until finalized, so it is skipped.
fn is_booted_default_rpm_ostree() -> Result<bool> {
    let output = Command::new("rpm-ostree")
        .args(["status", "--json"])
        .output()
        .context("Failed to execute 'rpm-ostree status --json'")?;
    if !output.status.success() {
        bail!(
            "'rpm-ostree status --json' failed with status: {}",
            output.status
        );
    }
    let json: Value = serde_json::from_slice(&output.stdout)
        .context("Failed to parse JSON from 'rpm-ostree status --json'")?;
    parse_rpm_ostree_booted_is_default(&json)
}

fn parse_rpm_ostree_booted_is_default(json: &Value) -> Result<bool> {
    let is_true = |d: &Value, key: &str| d.get(key).and_then(Value::as_bool).unwrap_or(false);
    let default = json
        .get("deployments")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow!("'rpm-ostree status --json' has no 'deployments' array"))?
        .iter()
        .find(|d| !is_true(d, "staged"))
        .ok_or_else(|| anyhow!("'rpm-ostree status --json' lists no bootable deployment"))?;
    Ok(is_true(default, "booted"))
}

fn get_bootc_deployment_id(key: &str) -> Option<String> {
    let mut args = vec!["status", "--json"];
    if key == "booted" {
        args.insert(1, "--booted");
    }

    let output = Command::new("bootc").args(&args).output().ok()?;

    if !output.status.success() {
        log::warn!("Error parsing bootc status");
        return None;
    }

    let json: Value = serde_json::from_slice(&output.stdout).ok()?;

    json.get("status")
        .and_then(|s| s.get(key))
        .and_then(|d| d.get("image"))
        .and_then(|i| i.get("imageDigest"))
        .and_then(|d| d.as_str())
        .map(|s| s.to_string())
}

fn get_rpm_ostree_deployment_id(key: &str) -> Option<String> {
    let output = Command::new("rpm-ostree")
        .args(["status", "--json"])
        .output()
        .ok()?;

    if !output.status.success() {
        log::warn!("Error parsing rpm-ostree status");
        return None;
    }

    let json: Value = serde_json::from_slice(&output.stdout).ok()?;
    let deployments = json.get("deployments")?.as_array()?;

    for deployment in deployments {
        if deployment
            .get(key)
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
        {
            return deployment
                .get("checksum")
                .and_then(|c| c.as_str())
                .map(|s| s.to_string());
        }
    }
    None
}

/// reboots the system if boot_counter is greater than 0 or can be forced too
pub fn handle_reboot(force: bool) -> Result<()> {
    if !force {
        let boot_counter = get_boot_counter()?;
        if boot_counter <= Some(0) {
            bail!("countdown ended, check greenboot-rollback status")
        };
    }
    log::info!("restarting the system");
    Command::new("systemctl").arg("reboot").status()?;
    Ok(())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RollbackMode {
    /// GRUB kernel fallback detected — bypass boot_counter and force rollback immediately.
    Forced,
    /// Normal healthcheck-driven rollback — respect boot_counter guard.
    Normal,
}

/// `RollbackMode::Forced` bypasses the boot_counter check entirely
/// (used when GRUB kernel fallback is detected and rollback must be made permanent).
/// `RollbackMode::Normal` only proceeds if boot_counter has reached zero.
pub fn handle_rollback(mode: RollbackMode) -> Result<()> {
    if mode == RollbackMode::Normal {
        let boot_counter = get_boot_counter()?;

        match boot_counter {
            None => {
                bail!(
                    "System is unhealthy but boot_counter is not set, manual intervention required"
                )
            }
            Some(counter) if counter > 0 => {
                bail!("Rollback not initiated as boot_counter is {}", counter)
            }
            _ => {}
        }
    }

    log::info!("Greenboot will now attempt to rollback to a previous deployment.");
    if let Some(deployment_cmd) = detect_os_deployment() {
        log::info!("Deployment manager '{deployment_cmd}' detected, attempting rollback.");
        let status = Command::new(deployment_cmd)
            .arg("rollback")
            .status()
            .context(format!("Failed to execute '{deployment_cmd} rollback'"))?;

        if !status.success() {
            bail!(
                "Rollback with '{}' failed with status: {}",
                deployment_cmd,
                status
            );
        }
    } else {
        bail!("Rollback only supported in bootc or rpm-ostree environment.");
    }
    Ok(())
}

/// writes greenboot status to motd.d/boot-status
pub fn handle_motd(state: &str) -> Result<()> {
    std::fs::write("/etc/motd.d/boot-status", format!("{state}.").as_bytes())
        .map_err(|err| anyhow!("Error writing motd: {}", err))
}

#[cfg(test)]
mod tests {
    use super::{
        get_bootc_deployment_id, get_rpm_ostree_deployment_id, handle_reboot, is_booted_default,
        is_booted_default_bootc, parse_bootc_booted_is_default, parse_rpm_ostree_booted_is_default,
    };
    use serde_json::json;
    use std::os::unix::fs::PermissionsExt;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::path::Path;
    use std::process::Command;
    use std::sync::Mutex;

    /// Serializes the `PATH` edits made by `with_stubs`.
    static PATH_LOCK: Mutex<()> = Mutex::new(());

    /// Runs `f` with stub executables (name, shell body) first on `PATH`.
    fn with_stubs<T>(bins: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        let _guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in bins {
            let path = dir.path().join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        let original = std::env::var_os("PATH").unwrap_or_default();
        let mut path = dir.path().as_os_str().to_owned();
        path.push(":");
        path.push(&original);
        // SAFETY: PATH is only changed while PATH_LOCK is held.
        unsafe { std::env::set_var("PATH", path) };
        let result = catch_unwind(AssertUnwindSafe(f));
        // SAFETY: as above.
        unsafe { std::env::set_var("PATH", original) };
        result.unwrap_or_else(|panic| resume_unwind(panic))
    }

    #[test]
    fn bootc_booted_is_default_unless_rollback_queued() {
        let status = |queued| json!({"status": {"booted": {}, "rollbackQueued": queued}});
        assert!(parse_bootc_booted_is_default(&status(false)).unwrap());
        assert!(!parse_bootc_booted_is_default(&status(true)).unwrap());
    }

    #[test]
    fn rpm_ostree_checks_first_bootable_deployment() {
        let status = |d| json!({ "deployments": d });
        let booted_second = status(json!([{"booted": false}, {"booted": true}]));
        let staged_first = status(json!([{"staged": true}, {"booted": true}]));
        assert!(!parse_rpm_ostree_booted_is_default(&booted_second).unwrap());
        assert!(parse_rpm_ostree_booted_is_default(&staged_first).unwrap());
    }

    #[test]
    fn bootc_unreadable_status_is_an_error() {
        for (status, reason) in [
            (json!({}), "no 'status' field"),
            (
                json!({"status": {"rollbackQueued": false}}),
                "no booted deployment",
            ),
            (
                json!({"status": {"booted": null, "rollbackQueued": false}}),
                "no booted deployment",
            ),
            (
                json!({"status": {"booted": {}}}),
                "no boolean 'rollbackQueued'",
            ),
            (
                json!({"status": {"booted": {}, "rollbackQueued": "false"}}),
                "no boolean 'rollbackQueued'",
            ),
        ] {
            let err = parse_bootc_booted_is_default(&status).unwrap_err();
            assert!(err.to_string().contains(reason), "{status}: {err}");
        }
    }

    #[test]
    fn rpm_ostree_unreadable_status_is_an_error() {
        for (status, reason) in [
            (json!({}), "no 'deployments' array"),
            (json!({"deployments": {}}), "no 'deployments' array"),
            (json!({"deployments": []}), "no bootable deployment"),
            (
                json!({"deployments": [{"staged": true}, {"staged": true}]}),
                "no bootable deployment",
            ),
        ] {
            let err = parse_rpm_ostree_booted_is_default(&status).unwrap_err();
            assert!(err.to_string().contains(reason), "{status}: {err}");
        }
    }

    #[test]
    fn bootc_deployment_id() {
        // `--booted` is only passed for the booted query.
        let bootc = r#"if [ "$2" = "--booted" ]; then
    printf '%s' '{"status":{"booted":{"image":{"imageDigest":"sha256:booted"}}}}'
else
    printf '%s' '{"status":{"staged":{"image":{"imageDigest":"sha256:staged"}}}}'
fi"#;
        with_stubs(&[("bootc", bootc)], || {
            assert_eq!(
                get_bootc_deployment_id("booted").as_deref(),
                Some("sha256:booted")
            );
            assert_eq!(
                get_bootc_deployment_id("staged").as_deref(),
                Some("sha256:staged")
            );
        });

        for body in [
            "exit 1",
            "printf 'not json'",
            r#"printf '%s' '{"status":{}}'"#,
        ] {
            with_stubs(&[("bootc", body)], || {
                assert_eq!(get_bootc_deployment_id("booted"), None, "{body}");
            });
        }
    }

    #[test]
    fn rpm_ostree_deployment_id() {
        let rpm_ostree = r#"printf '%s' '{"deployments":[{"staged":true,"checksum":"staged-sum"},{"booted":true,"checksum":"booted-sum"}]}'"#;
        with_stubs(&[("rpm-ostree", rpm_ostree)], || {
            assert_eq!(
                get_rpm_ostree_deployment_id("booted").as_deref(),
                Some("booted-sum")
            );
            assert_eq!(
                get_rpm_ostree_deployment_id("staged").as_deref(),
                Some("staged-sum")
            );
        });

        for body in [
            "exit 1",
            "printf 'not json'",
            r#"printf '%s' '{}'"#,
            r#"printf '%s' '{"deployments":[{"booted":false,"checksum":"abc"}]}'"#,
        ] {
            with_stubs(&[("rpm-ostree", body)], || {
                assert_eq!(get_rpm_ostree_deployment_id("booted"), None, "{body}");
            });
        }
    }

    /// Only the refusing path is tested: any other path runs `systemctl reboot`.
    #[test]
    fn reboot_is_refused_once_the_boot_counter_is_exhausted() {
        for listing in ["boot_counter=0", ""] {
            // Answers only for the real grubenv; grub.rs tests running in
            // parallel get the real binary for their temp files.
            let grub = format!(
                r#"if [ "$1" != "/boot/grub2/grubenv" ]; then
    for real in /usr/bin/grub2-editenv /usr/sbin/grub2-editenv /bin/grub2-editenv; do
        [ -x "$real" ] && exec "$real" "$@"
    done
    exit 127
fi
printf '%s\n' '{listing}' 'greenboot_test_stub=1'"#
            );
            with_stubs(&[("grub2-editenv", &grub), ("systemctl", "exit 0")], || {
                // Make sure the stub, not the real grubenv, is being read
                // before calling anything that could reboot.
                let out = Command::new("grub2-editenv")
                    .args(["/boot/grub2/grubenv", "list"])
                    .output()
                    .unwrap();
                assert!(String::from_utf8_lossy(&out.stdout).contains("greenboot_test_stub=1"));

                let err = handle_reboot(false).unwrap_err().to_string();
                assert!(err.contains("countdown ended"), "{listing:?}: {err}");
            });
        }
    }

    #[test]
    fn is_booted_default_follows_the_detected_manager() {
        let bootc = r#"printf '%s' '{"status":{"booted":{"image":{"imageDigest":"sha256:x"}},"rollbackQueued":false}}'"#;
        with_stubs(&[("bootc", bootc)], || {
            // Detection needs /run/ostree-booted, which no stub can fake.
            if Path::new("/run/ostree-booted").exists() {
                assert!(is_booted_default().unwrap());
            } else {
                let err = is_booted_default().unwrap_err().to_string();
                assert!(err.contains("not a bootc or rpm-ostree system"), "{err}");
            }
        });
    }

    #[test]
    fn is_booted_default_bootc_reads_bootc_status() {
        for (queued, expected) in [("false", true), ("true", false)] {
            let bootc = r#"printf '%s' '{"status":{"booted":{},"rollbackQueued":QUEUED}}'"#
                .replace("QUEUED", queued);
            with_stubs(&[("bootc", &bootc)], || {
                assert_eq!(is_booted_default_bootc().unwrap(), expected, "{queued}");
            });
        }

        for (body, message) in [
            ("exit 3", "'bootc status --json' failed"),
            ("printf 'not json'", "Failed to parse JSON"),
        ] {
            with_stubs(&[("bootc", body)], || {
                let err = is_booted_default_bootc().unwrap_err().to_string();
                assert!(err.contains(message), "{body}: {err}");
            });
        }
    }
}
