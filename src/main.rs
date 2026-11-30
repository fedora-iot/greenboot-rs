// SPDX-License-Identifier: BSD-3-Clause

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand, ValueEnum};
use config::{Config, File, FileFormat};
use greenboot::{
    RollbackMode, get_boot_counter, get_fallback, get_next_deployment_id, get_rollback_trigger,
    handle_motd, handle_reboot, handle_rollback, run_diagnostics, run_green, run_red,
    set_boot_counter, set_boot_status, set_fallback, set_next_deployment_id, unset_boot_counter,
    unset_fallback, unset_next_deployment_id, unset_rollback_trigger,
};
use greenboot::{
    detect_os_deployment, get_booted_deployment_id, get_staged_deployment_id, is_booted_default,
};
use greenboot::{is_boot_rw, remount_boot_ro, remount_boot_rw};
use std::{fs, process::Command, sync::OnceLock};

/// greenboot config path
static GREENBOOT_CONFIG_FILE: &str = "/etc/greenboot/greenboot.conf";

#[derive(Parser)]
#[clap(author, version, about, long_about = None)]
#[clap(propagate_version = true)]
/// cli parameters for greenboot
struct Cli {
    #[clap(value_enum, short, long, default_value_t = LogLevel::Info)]
    log_level: LogLevel,
    #[clap(subcommand)]
    command: Commands,
}
#[derive(Debug)]
/// config params for greenboot
struct GreenbootConfig {
    max_reboot: u16,
    disabled_healthchecks: Vec<String>,
}

impl GreenbootConfig {
    pub fn get_config() -> Self {
        Self::get_config_at(GREENBOOT_CONFIG_FILE)
    }

    fn get_config_at(path: &str) -> Self {
        let mut config = Self {
            max_reboot: 3,                 // Default value
            disabled_healthchecks: vec![], //empty list
        };

        let contents = match fs::read_to_string(path) {
            Ok(contents) => contents,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                log::debug!("Config file {path} not found, using defaults");
                return config;
            }
            Err(error) => {
                log::warn!("Failed to read config file {path}: {error}; using defaults");
                return config;
            }
        };
        // Fold multiline Bash arrays before passing the config to the INI parser.
        if let Ok(parsed_config) = Config::builder()
            .add_source(File::from_str(
                &fold_multiline_healthchecks(&contents),
                FileFormat::Ini,
            ))
            .build()
        {
            config.max_reboot = match parsed_config.get_int("GREENBOOT_MAX_BOOT_ATTEMPTS") {
                Ok(max) => max as u16,
                Err(_) => {
                    log::debug!(
                        "GREENBOOT_MAX_BOOT_ATTEMPTS not found in config using default value : 3"
                    );
                    3_u16
                }
            };

            config.disabled_healthchecks = match parsed_config.get_string("DISABLED_HEALTHCHECKS") {
                Ok(raw_disabled_str) => parse_bash_array_string(&raw_disabled_str),
                Err(_) => {
                    log::debug!(
                        "DISABLED_HEALTHCHECKS key not found in config, using default empty list."
                    );
                    vec![]
                }
            };
        }

        config
    }
}

/// Strip a Bash comment without truncating quoted or escaped hashes in words.
fn strip_bash_comment(line: &str) -> &str {
    let mut quote = None;
    let mut escaped = false;
    let mut word_start = true;

    for (index, ch) in line.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }

        match (quote, ch) {
            (Some('\''), '\'') | (Some('"'), '"') => quote = None,
            (Some('\''), _) => {}
            (_, '\\') => {
                escaped = true;
                word_start = false;
            }
            (Some(_), _) => {}
            (None, '\'' | '"') => {
                quote = Some(ch);
                word_start = false;
            }
            (None, '#') if word_start => return &line[..index],
            (None, _) => word_start = ch.is_whitespace() || matches!(ch, '(' | ')'),
        }
    }

    line
}

/// Convert a multiline DISABLED_HEALTHCHECKS array to one INI value.
fn fold_multiline_healthchecks(contents: &str) -> String {
    let mut folded = String::with_capacity(contents.len());
    let mut in_array = false;

    for line in contents.lines() {
        let starts_array = !in_array
            && line.split_once('=').is_some_and(|(key, value)| {
                key.trim() == "DISABLED_HEALTHCHECKS" && value.trim_start().starts_with('(')
            });
        let line = if in_array || starts_array {
            strip_bash_comment(line).trim_end()
        } else {
            line
        };

        if in_array {
            let item = line.trim();
            if item.is_empty() {
                continue;
            }
            folded.push(' ');
            folded.push_str(item);
            if item.ends_with(')') {
                folded.push('\n');
                in_array = false;
            }
        } else {
            folded.push_str(line);
            if starts_array && !line.ends_with(')') {
                in_array = true;
            } else {
                folded.push('\n');
            }
        }
    }

    if in_array {
        folded.push('\n');
    }

    folded
}

#[derive(Copy, Clone, PartialEq, Eq, PartialOrd, Ord, ValueEnum)]
/// log level for journald logging
enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
    Off,
}

impl LogLevel {
    fn to_log(self) -> log::LevelFilter {
        match self {
            LogLevel::Trace => log::LevelFilter::Trace,
            LogLevel::Debug => log::LevelFilter::Debug,
            LogLevel::Info => log::LevelFilter::Info,
            LogLevel::Warn => log::LevelFilter::Warn,
            LogLevel::Error => log::LevelFilter::Error,
            LogLevel::Off => log::LevelFilter::Off,
        }
    }
}

#[derive(Subcommand)]
/// params that greenboot accepts
///
/// greenboot health-check -> runs the custom health checks
///
/// greenboot set-rollback-trigger -> sets rollback trigger flag for next boot
enum Commands {
    HealthCheck,
    SetRollbackTrigger,
}

/// Determine if we're executing inside a containerized environment.
fn running_in_container() -> bool {
    static IS_CONTAINER: OnceLock<bool> = OnceLock::new();
    *IS_CONTAINER.get_or_init(|| {
        match Command::new("systemd-detect-virt")
            .arg("--container")
            .status()
        {
            Ok(status) => {
                if status.success() {
                    log::debug!("systemd-detect-virt detected container environment ({status})");
                    true
                } else {
                    log::debug!("systemd-detect-virt reported non-container context ({status})");
                    false
                }
            }
            Err(err) => {
                log::debug!("Unable to determine container state via systemd-detect-virt: {err}");
                false
            }
        }
    })
}

/// Execute a mutating GRUB operation while ensuring /boot is temporarily remounted RW if needed
fn with_boot_rw<F>(f: F) -> Result<()>
where
    F: FnOnce() -> Result<()>,
{
    if running_in_container() {
        log::info!("Container environment detected; skipping /boot remounts");
        return f();
    }

    let was_rw =
        is_boot_rw().map_err(|e| anyhow::anyhow!("Failed to check boot mount state: {}", e))?;

    log::info!(
        "Initial /boot mount state: {}",
        if was_rw { "rw" } else { "ro" }
    );

    if !was_rw {
        log::info!("Remounting /boot as rw for operation");
        remount_boot_rw().context("Failed to remount /boot as rw")?;
    } else {
        log::info!("/boot is already rw; no remount needed");
    }

    let op_result = f();

    if !was_rw {
        log::info!("Restoring /boot mount to ro");
        remount_boot_ro().context("Failed to remount /boot as ro")?;
    }

    op_result
}

/// Check if greenboot-rollback.service successfully ran in the previous boot
fn check_previous_rollback() -> Result<bool> {
    log::debug!("Checking journalctl for previous rollback attempts...");

    let output = Command::new("journalctl")
        .arg("-b")
        .arg("-1")
        .arg("-u")
        .arg("greenboot-healthcheck.service")
        .arg("--no-pager")
        .output()
        .context("Failed to execute journalctl command to check rollback status")?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        // Check if failure is due to missing previous boot (expected on first boot)
        // Different systemd versions use different error messages:
        // - systemd 255+ (RHEL 10.2): "No journal boot entry found for the specified boot"
        // - systemd 252 (RHEL 9.8): "Data from the specified boot (-1) is not available: No such boot ID in journal"
        if stderr.contains("No journal boot entry found for the specified boot")
            || stderr.contains(
                "Data from the specified boot (-1) is not available: No such boot ID in journal",
            )
        {
            log::info!(
                "No previous boot journal available (expected on first boot or systems with non-persistent journal). Skipping rollback check."
            );
            return Ok(false);
        }
        // For other failures, warn and continue in degraded mode
        // greenboot can still function without rollback detection
        log::warn!(
            "journalctl command failed with status: {}. stderr: {}. Continuing without rollback detection.",
            output.status,
            stderr.trim()
        );
        return Ok(false);
    }

    let journal_output = String::from_utf8_lossy(&output.stdout);

    if journal_output.trim().is_empty() || journal_output.contains("-- No entries --") {
        log::debug!("No rollback service logs found in previous boot");
        return Ok(false);
    }

    // Check for specific success indicators
    let success = journal_output.contains("Rollback successful");

    log::debug!("Rollback detection result: {success}");
    Ok(success)
}

/// Result of comparing the recorded `greenboot_next_deployment_id`
/// against the booted deployment.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FallbackCheck {
    /// No trigger set, IDs match, or the state couldn't be determined.
    NoFallback,
    /// Mismatch, but the booted deployment is the default: the staged
    /// update was never finalized.
    StaleTrigger,
    /// Mismatch and the booted deployment is not the default: GRUB fell
    /// back to the previous deployment.
    RealFallback,
}

/// Detect GRUB-level kernel fallback by comparing the stored next_deployment_id
/// against the currently booted deployment. A mismatch is only a real fallback
/// when the booted deployment is not the default; if it is the default, the
/// staged update was never finalized and the trigger is stale.
fn detect_grub_fallback() -> FallbackCheck {
    let expected_id = match get_next_deployment_id() {
        Ok(Some(id)) => id,
        Ok(None) => return FallbackCheck::NoFallback,
        Err(e) => {
            log::error!("{e}");
            return FallbackCheck::NoFallback;
        }
    };

    let booted_id = match get_booted_deployment_id() {
        Some(id) => id,
        None => {
            log::warn!("Could not determine booted deployment ID, skipping fallback detection");
            return FallbackCheck::NoFallback;
        }
    };

    classify_fallback(&expected_id, &booted_id, is_booted_default)
}

/// Decide between no fallback, a stale trigger and a real fallback.
/// `booted_is_default` is only called when the IDs differ.
fn classify_fallback(
    expected_id: &str,
    booted_id: &str,
    booted_is_default: impl FnOnce() -> Result<bool>,
) -> FallbackCheck {
    if booted_id == expected_id {
        return FallbackCheck::NoFallback;
    }

    match booted_is_default() {
        Ok(true) => {
            log::warn!(
                "Trigger set for deployment {expected_id} but booted {booted_id} is the default deployment; update was never finalized"
            );
            FallbackCheck::StaleTrigger
        }
        Ok(false) => {
            log::warn!(
                "GRUB kernel fallback detected: expected deployment {expected_id}, booted {booted_id}"
            );
            FallbackCheck::RealFallback
        }
        Err(e) => {
            log::warn!("Cannot determine deployment order ({e}); skipping fallback handling");
            FallbackCheck::NoFallback
        }
    }
}

/// Generate appropriate MOTD message with optional fallback prefix
/// Generate MOTD message using pre-checked rollback status
fn generate_motd_message(base_msg: &str, previous_rollback: bool) -> Result<String> {
    let prefix = if previous_rollback {
        match detect_os_deployment() {
            Some(manager) => {
                format!(
                    "FALLBACK BOOT DETECTED! Default {manager} deployment has been rolled back.\n"
                )
            }
            None => String::from(""),
        }
    } else {
        String::from("")
    };
    Ok(format!("{prefix}{base_msg}"))
}

/// triggers the diagnostics followed by the action on the outcome
/// this also handles setting the grub variables and system restart
fn health_check() -> Result<()> {
    let config = GreenbootConfig::get_config();
    log::debug!("{config:?}");

    let container_mode = running_in_container();
    if container_mode {
        log::info!("Container environment detected; skipping reboot and rollback handling");
    }

    let mut previous_rollback = false;

    if !container_mode {
        enum BootState {
            GrubFallback,
            PreviousRollback,
            NormalBoot,
            StaleTrigger,
        }

        let boot_state = match detect_grub_fallback() {
            FallbackCheck::RealFallback => BootState::GrubFallback,
            FallbackCheck::StaleTrigger => BootState::StaleTrigger,
            FallbackCheck::NoFallback if check_previous_rollback().unwrap_or(false) => {
                BootState::PreviousRollback
            }
            FallbackCheck::NoFallback => BootState::NormalBoot,
        };

        match boot_state {
            BootState::GrubFallback => {
                previous_rollback = true;
                log::info!("GRUB kernel fallback detected - new deployment failed to boot");
                log::info!(
                    "Making GRUB fallback permanent by rolling back to the currently booted deployment"
                );
                match handle_rollback(RollbackMode::Forced) {
                    Ok(()) => {
                        log::info!("Rollback to previous deployment completed successfully");
                        with_boot_rw(|| {
                            unset_next_deployment_id()?;
                            unset_fallback()
                        })
                        .unwrap_or_else(|e| {
                            log::error!("Failed to clear grub vars after rollback: {e}")
                        });
                    }
                    Err(e) => log::error!("Failed to make GRUB fallback permanent: {e}"),
                }
            }
            BootState::PreviousRollback => {
                previous_rollback = true;
                match detect_os_deployment() {
                    Some(manager) => log::info!(
                        "FALLBACK BOOT DETECTED! Default {manager} deployment has been rolled back."
                    ),
                    None => {
                        log::info!("FALLBACK BOOT DETECTED! Cannot determine the deployment type.")
                    }
                }
            }
            BootState::NormalBoot => {
                if get_fallback().unwrap_or(false) {
                    log::info!(
                        "Kernel booted successfully, disarming GRUB fallback before healthchecks"
                    );
                    with_boot_rw(unset_fallback).unwrap_or_else(|e: anyhow::Error| {
                        log::error!("Failed to unset GRUB fallback: {e}")
                    });
                }
            }
            BootState::StaleTrigger => {
                log::info!("Update was never finalized; clearing stale rollback trigger");
                with_boot_rw(|| {
                    unset_next_deployment_id()?;
                    unset_fallback()
                })
                .unwrap_or_else(|e| log::error!("Failed to clear stale grub vars: {e}"));
            }
        }
    }

    handle_motd(&generate_motd_message(
        "Greenboot healthcheck is in progress",
        previous_rollback,
    )?)?;

    match run_diagnostics(config.disabled_healthchecks) {
        Ok(_) => {
            log::info!("greenboot health-check passed.");
            let errors = run_green();
            if !errors.is_empty() {
                log::error!("There is a problem with green script runner");
                errors.iter().for_each(|e| log::error!("{e}"));
            }

            handle_motd(&generate_motd_message(
                "Greenboot healthcheck passed - status is GREEN",
                previous_rollback,
            )?)
            .unwrap_or_else(|e| log::error!("cannot set motd: {e}"));

            if !container_mode {
                with_boot_rw(|| set_boot_status(true))?;
                // Unset rollback triggers on successful health check
                if get_next_deployment_id().unwrap_or(None).is_some() {
                    with_boot_rw(unset_next_deployment_id)
                        .unwrap_or_else(|e| log::error!("Failed to unset next-deployment-id: {e}"));
                }
                // Also unset legacy trigger (≤ v0.16.4 compatibility) if present
                if get_rollback_trigger().unwrap_or(false) {
                    with_boot_rw(unset_rollback_trigger).unwrap_or_else(|e| {
                        log::error!("Failed to unset legacy rollback trigger: {e}")
                    });
                }
            }

            Ok(())
        }
        Err(e) => {
            log::error!("Greenboot error: {e}");

            handle_motd(&generate_motd_message(
                "Greenboot healthcheck failed - status is RED",
                previous_rollback,
            )?)
            .unwrap_or_else(|e| log::error!("cannot set motd: {e}"));
            let errors = run_red();
            if !errors.is_empty() {
                log::error!("There is a problem with red script runner");
                errors.iter().for_each(|e| log::error!("{e}"));
            }

            if !container_mode {
                with_boot_rw(|| set_boot_status(false))
                    .unwrap_or_else(|e| log::error!("cannot set boot_status: {e}"));

                // Check if boot_counter is 0 (exhausted retries) or if no counter is set
                match get_boot_counter()? {
                    Some(counter) if counter > 0 => {
                        // Still have retries left, just reboot
                        log::info!("Boot counter is {counter}, rebooting to try again");
                        handle_reboot(false).unwrap_or_else(|e| log::error!("cannot reboot: {e}"));
                    }
                    Some(_) => {
                        // Boot counter reached 0 (or negative) - check rollback trigger
                        // Check both new (greenboot_next_deployment_id) and legacy (greenboot_rollback_trigger) formats
                        let has_new_trigger = get_next_deployment_id().unwrap_or(None).is_some();
                        let has_legacy_trigger = get_rollback_trigger().unwrap_or(false);

                        if has_legacy_trigger {
                            log::info!(
                                "Boot counter exhausted and legacy rollback trigger is set (greenboot_rollback_trigger=1) - initiating rollback for backward compatibility"
                            );
                        } else if has_new_trigger {
                            log::info!(
                                "Boot counter exhausted and next-deployment-id is set - initiating rollback"
                            );
                        } else {
                            log::warn!(
                                "Boot counter exhausted but no rollback trigger set (neither greenboot_next_deployment_id nor greenboot_rollback_trigger) - manual intervention required"
                            );
                            bail!("Manual intervention required - no rollback trigger");
                        }

                        handle_rollback(RollbackMode::Normal)
                            .context("Manual intervention required - rollback failed")?;
                        log::info!("Rollback successful");
                        with_boot_rw(|| {
                            unset_boot_counter()?;
                            unset_next_deployment_id()?;
                            unset_rollback_trigger()
                        })?;
                        handle_reboot(true)?;
                    }
                    None => {
                        // No boot counter set - this is the first failure, set it and reboot
                        log::info!(
                            "First health check failure, setting boot counter to {}",
                            config.max_reboot
                        );
                        with_boot_rw(|| set_boot_counter(config.max_reboot))
                            .unwrap_or_else(|e| log::error!("cannot set boot_counter: {e}"));
                        handle_reboot(false).unwrap_or_else(|e| log::error!("cannot reboot: {e}"));
                    }
                }
            }

            bail!("greenboot healthcheck failed")
        }
    }
}

// This function parses a string expected in bash-array format like
// `( "item1" "item2" ... )` into a Vec<String>.
fn parse_bash_array_string(raw_str: &str) -> Vec<String> {
    log::debug!("Attempting to parse raw bash-array string: '{raw_str}'");

    if raw_str.starts_with('(') && raw_str.ends_with(')') {
        // Remove the outer parentheses
        let content = raw_str.trim_start_matches('(').trim_end_matches(')');

        // Split by whitespace, trim quotes from each part, and filter out empty strings
        let parsed_list: Vec<String> = content
            .split_whitespace()
            .map(|s| s.trim_matches('"').to_string())
            .filter(|s| !s.is_empty())
            .collect();

        log::debug!("Parsed list from bash-array string: {parsed_list:?}");
        parsed_list
    } else if !raw_str.trim().is_empty() {
        // If the string is not empty but doesn't match the expected format,
        // log a warning and return an empty list.
        log::warn!(
            "String ('{raw_str}') is not in the expected bash-array format '( \"item1\" ... )'. Treating as empty list."
        );
        vec![]
    } else {
        // If the string is empty (e.g., "DISABLED_HEALTHCHECKS=" or "DISABLED_HEALTHCHECKS=()"),
        // it correctly results in an empty list.
        log::debug!("Bash-array string is empty or effectively empty, resulting in an empty list.");
        vec![]
    }
}

fn main() -> Result<()> {
    let cli = Cli::parse();
    pretty_env_logger::formatted_builder()
        .filter_level(cli.log_level.to_log())
        .init();

    match cli.command {
        Commands::HealthCheck => health_check(),
        Commands::SetRollbackTrigger => {
            if running_in_container() {
                log::info!("Container environment detected; skipping rollback trigger updates");
                return Ok(());
            }

            let deployment_id = match get_staged_deployment_id() {
                Some(id) => id,
                None => {
                    log::info!("No staged deployment found; nothing to do.");
                    return Ok(());
                }
            };

            log::info!("Setting rollback trigger for deployment: {deployment_id}");
            with_boot_rw(|| {
                set_next_deployment_id(&deployment_id)?;
                set_fallback()
            })?;
            log::info!("Rollback trigger set successfully.");
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{FallbackCheck, GreenbootConfig, classify_fallback, strip_bash_comment};
    use std::fs;
    use tempfile::NamedTempFile;

    fn read_config(contents: &str) -> GreenbootConfig {
        let file = NamedTempFile::new().unwrap();
        fs::write(file.path(), contents).unwrap();
        GreenbootConfig::get_config_at(file.path().to_str().unwrap())
    }

    #[test]
    fn parses_reported_multiline_disabled_healthchecks_format() {
        let config = read_config(concat!(
            "GREENBOOT_MAX_BOOT_ATTEMPTS=5\n",
            "DISABLED_HEALTHCHECKS=( \n",
            "    \"01_repository_dns_check.sh\" \n",
            "    \"02_watchdog.sh\" \n",
            ")\n",
        ));

        assert_eq!(config.max_reboot, 5);
        assert_eq!(
            config.disabled_healthchecks,
            ["01_repository_dns_check.sh", "02_watchdog.sh"]
        );
    }

    #[test]
    fn multiline_disabled_healthchecks_preserve_other_settings() {
        let config = read_config(
            r#"DISABLED_HEALTHCHECKS=(
    # These checks are disabled on this system.
    "01_repository_dns_check.sh"
    "02_watchdog.sh"
)
GREENBOOT_MAX_BOOT_ATTEMPTS=5
"#,
        );

        assert_eq!(config.max_reboot, 5);
        assert_eq!(
            config.disabled_healthchecks,
            ["01_repository_dns_check.sh", "02_watchdog.sh"]
        );
    }

    #[test]
    fn multiline_disabled_healthchecks_allow_inline_comments() {
        let config = read_config(
            r#"DISABLED_HEALTHCHECKS=( # This comment mentions a closing parenthesis: )
    "01_repository_dns_check.sh" # Skip DNS checks.
    # Skip the watchdog too.
    "02_watchdog.sh" # Another comment.
) # End of disabled checks.
GREENBOOT_MAX_BOOT_ATTEMPTS=5
"#,
        );

        assert_eq!(config.max_reboot, 5);
        assert_eq!(
            config.disabled_healthchecks,
            ["01_repository_dns_check.sh", "02_watchdog.sh"]
        );
    }

    #[test]
    fn multiline_disabled_healthchecks_preserve_hashes_in_script_names() {
        let config = read_config(
            r##"DISABLED_HEALTHCHECKS=(
    "network#check.sh" # Ignore this comment.
    "#watchdog.sh"
    other#check.sh
) # End of disabled checks.
GREENBOOT_MAX_BOOT_ATTEMPTS=5
"##,
        );

        assert_eq!(config.max_reboot, 5);
        assert_eq!(
            config.disabled_healthchecks,
            ["network#check.sh", "#watchdog.sh", "other#check.sh"]
        );
    }

    #[test]
    fn single_line_disabled_healthchecks_allow_trailing_comments() {
        let config = read_config(
            "DISABLED_HEALTHCHECKS=(\"02_watchdog.sh\") # Skip watchdog.\nGREENBOOT_MAX_BOOT_ATTEMPTS=5\n",
        );

        assert_eq!(config.max_reboot, 5);
        assert_eq!(config.disabled_healthchecks, ["02_watchdog.sh"]);
    }

    #[test]
    fn strips_only_unquoted_comments_at_word_boundaries() {
        for (line, expected) in [
            ("# comment", ""),
            ("name#check.sh # comment", "name#check.sh "),
            ("'name#check.sh' # comment", "'name#check.sh' "),
            (r#""name#check.sh" # comment"#, r#""name#check.sh" "#),
            (
                r##""name\"#check.sh" # comment"##,
                r##""name\"#check.sh" "##,
            ),
            (r"\#check.sh # comment", r"\#check.sh "),
            (r"name\ #check.sh # comment", r"name\ #check.sh "),
            ("(# comment", "("),
            (")# comment", ")"),
        ] {
            assert_eq!(strip_bash_comment(line), expected, "input: {line:?}");
        }
    }

    #[test]
    fn parses_multiline_array_with_items_on_parenthesis_lines() {
        let config = read_config(concat!(
            "DISABLED_HEALTHCHECKS=(\"01_repository_dns_check.sh\"\n",
            "\n",
            "    \"02_watchdog.sh\")\n",
        ));

        assert_eq!(
            config.disabled_healthchecks,
            ["01_repository_dns_check.sh", "02_watchdog.sh"]
        );
    }

    #[test]
    fn empty_multiline_disabled_healthchecks_array() {
        let config = read_config(
            "DISABLED_HEALTHCHECKS=(\n    # No checks disabled.\n) # Empty list.\nGREENBOOT_MAX_BOOT_ATTEMPTS=5\n",
        );

        assert_eq!(config.max_reboot, 5);
        assert!(config.disabled_healthchecks.is_empty());
    }

    #[test]
    fn missing_or_unreadable_configs_use_defaults() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.conf");
        let invalid = dir.path().join("invalid.conf");
        fs::write(&invalid, [0xff, 0xfe]).unwrap();

        for path in [missing.as_path(), invalid.as_path(), dir.path()] {
            let config = GreenbootConfig::get_config_at(path.to_str().unwrap());

            assert_eq!(config.max_reboot, 3);
            assert!(config.disabled_healthchecks.is_empty());
        }
    }

    #[test]
    fn missing_disabled_healthchecks_entry_uses_empty_list() {
        let config = read_config("GREENBOOT_MAX_BOOT_ATTEMPTS=5\n");

        assert_eq!(config.max_reboot, 5);
        assert!(config.disabled_healthchecks.is_empty());
    }

    #[test]
    fn single_line_and_empty_disabled_healthchecks_still_parse() {
        let config = read_config(
            "GREENBOOT_MAX_BOOT_ATTEMPTS=4\nDISABLED_HEALTHCHECKS=(\"01_repository_dns_check.sh\" \"02_watchdog.sh\")\n",
        );
        assert_eq!(config.max_reboot, 4);
        assert_eq!(
            config.disabled_healthchecks,
            ["01_repository_dns_check.sh", "02_watchdog.sh"]
        );

        let empty = read_config("DISABLED_HEALTHCHECKS=()\n");
        assert_eq!(empty.max_reboot, 3);
        assert!(empty.disabled_healthchecks.is_empty());
    }

    #[test]
    fn matching_ids_are_not_a_fallback_and_skip_order_check() {
        let result = classify_fallback("abc", "abc", || panic!("order check must not run"));
        assert_eq!(result, FallbackCheck::NoFallback);
    }

    #[test]
    fn mismatch_on_default_deployment_is_stale_trigger() {
        let result = classify_fallback("new", "old", || Ok(true));
        assert_eq!(result, FallbackCheck::StaleTrigger);
    }

    #[test]
    fn mismatch_on_non_default_deployment_is_real_fallback() {
        let result = classify_fallback("new", "old", || Ok(false));
        assert_eq!(result, FallbackCheck::RealFallback);
    }

    #[test]
    fn unknown_deployment_order_does_nothing() {
        let result = classify_fallback("new", "old", || anyhow::bail!("bootc status failed"));
        assert_eq!(result, FallbackCheck::NoFallback);
    }
}
