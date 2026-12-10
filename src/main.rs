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

/// Outcome of inspecting the previous boot's greenboot journal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PreviousJournal {
    /// Previous boot journal is readable and contains "Rollback successful".
    RollbackConfirmed,
    /// Previous boot journal is readable and shows no rollback.
    NoRollback,
    /// Previous boot journal is missing, unreadable or empty.
    Unavailable,
}

/// Pure decision logic for the previous-boot journal check, separated from
/// live subprocess execution so it can be unit tested.
fn classify_previous_journal(status_success: bool, stderr: &str, stdout: &str) -> PreviousJournal {
    if !status_success {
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
        } else {
            log::warn!(
                "journalctl command failed. stderr: {}. Continuing without rollback detection.",
                stderr.trim()
            );
        }
        return PreviousJournal::Unavailable;
    }

    if stdout.trim().is_empty() || stdout.contains("-- No entries --") {
        log::debug!("No rollback service logs found in previous boot");
        return PreviousJournal::Unavailable;
    }

    if stdout.contains("Rollback successful") {
        PreviousJournal::RollbackConfirmed
    } else {
        PreviousJournal::NoRollback
    }
}

/// Check if greenboot-rollback.service successfully ran in the previous boot
fn check_previous_rollback() -> Result<PreviousJournal> {
    log::debug!("Checking journalctl for previous rollback attempts...");

    let output = Command::new("journalctl")
        .arg("-b")
        .arg("-1")
        .arg("-u")
        .arg("greenboot-healthcheck.service")
        .arg("--no-pager")
        .output()
        .context("Failed to execute journalctl command to check rollback status")?;

    let stderr = String::from_utf8_lossy(&output.stderr);
    let stdout = String::from_utf8_lossy(&output.stdout);
    let result = classify_previous_journal(output.status.success(), &stderr, &stdout);
    log::debug!("Rollback detection result: {result:?}");
    Ok(result)
}

/// Decide whether the grubenv fallback state is a rollback breadcrumb or a
/// pending staged deployment. `ostree-finalize-staged` arms fallback=1 plus
/// greenboot_next_deployment_id when a deployment is staged; `handle_rollback`
/// re-arms fallback=1 with no next_deployment_id. Only the latter is a
/// rollback breadcrumb.
fn breadcrumb_indicators(
    fallback: bool,
    staged_pending: bool,
    legacy_trigger: bool,
    ostree_not_default: bool,
) -> bool {
    (fallback && !staged_pending) || legacy_trigger || ostree_not_default
}

/// Secondary fallback indicators, consulted when the previous boot journal
/// cannot confirm (or rule out) a rollback. Never treats an unreadable or
/// misresolved journal as proof that no rollback occurred.
fn secondary_rollback_indicators() -> bool {
    let fallback = get_fallback().unwrap_or(false);
    let legacy_trigger = get_rollback_trigger().unwrap_or(false);
    // A staged deployment carries fallback=1 plus greenboot_next_deployment_id;
    // a missing/read-failed next_deployment_id means fallback is the breadcrumb.
    let staged_pending = matches!(get_next_deployment_id(), Ok(Some(_)));
    // On rpm-ostree, a booted deployment that is not the default indicates
    // the system came up on the fallback deployment.
    let ostree_not_default = matches!(detect_os_deployment(), Some("rpm-ostree"))
        && matches!(is_booted_default(), Ok(false));
    let breadcrumb =
        breadcrumb_indicators(fallback, staged_pending, legacy_trigger, ostree_not_default);
    if breadcrumb {
        log::info!(
            "Secondary rollback indicators: grubenv fallback={fallback}, staged deployment pending={staged_pending}, greenboot_rollback_trigger={legacy_trigger}, rpm-ostree booted not default={ostree_not_default}"
        );
    }
    breadcrumb
}

/// Pure boot-state resolution, separated for unit testing.
fn resolve_boot_state(
    grub_fallback: Option<BootState>,
    journal: PreviousJournal,
    secondary_indicators: bool,
) -> BootState {
    if let Some(state) = grub_fallback {
        return state;
    }
    match journal {
        PreviousJournal::RollbackConfirmed => BootState::PreviousRollback,
        PreviousJournal::NoRollback | PreviousJournal::Unavailable => {
            if secondary_indicators {
                let reason = match journal {
                    PreviousJournal::Unavailable => "unavailable",
                    _ => "readable but shows no rollback",
                };
                log::warn!(
                    "Previous boot journal {reason} but fallback indicators are present; assuming a rollback occurred"
                );
                BootState::PreviousRollback
            } else {
                BootState::NormalBoot
            }
        }
    }
}

/// Disarms GRUB fallback if it is armed. Logs the disarm and any failure so
/// a silent no-op is observable in the journal.
fn disarm_grub_fallback_if_armed() {
    match get_fallback() {
        Ok(true) => {
            log::info!("Kernel booted successfully, disarming GRUB fallback before healthchecks");
            with_boot_rw(unset_fallback).unwrap_or_else(|e: anyhow::Error| {
                log::error!("Failed to unset GRUB fallback: {e}")
            });
        }
        Ok(false) => {}
        Err(e) => {
            log::warn!("Could not read GRUB fallback state before healthchecks: {e}")
        }
    }
}

/// Boot state, decided before the healthchecks run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BootState {
    /// ID mismatch, booted deployment is not the default.
    GrubFallback,
    /// ID mismatch, booted deployment is the default (stale ID).
    UnfinalizedUpdate,
    /// Previous boot rolled back successfully.
    PreviousRollback,
    /// Fallback state couldn't be determined; leave grub vars untouched.
    Unknown,
    /// None of the above.
    NormalBoot,
}

/// Compare the stored next_deployment_id with the booted deployment.
/// Returns `None` if no ID is stored or it matches the booted deployment.
fn detect_grub_fallback() -> Option<BootState> {
    let expected_id = match get_next_deployment_id() {
        Ok(Some(id)) => id,
        Ok(None) => return None,
        Err(e) => {
            log::error!("{e}");
            return Some(BootState::Unknown);
        }
    };

    let booted_id = match get_booted_deployment_id() {
        Some(id) => id,
        None => {
            log::warn!("Could not determine booted deployment ID, skipping fallback detection");
            return Some(BootState::Unknown);
        }
    };

    classify_fallback(&expected_id, &booted_id, is_booted_default)
}

/// `booted_is_default` is only called when the IDs differ.
fn classify_fallback(
    expected_id: &str,
    booted_id: &str,
    booted_is_default: impl FnOnce() -> Result<bool>,
) -> Option<BootState> {
    if booted_id == expected_id {
        return None;
    }

    match booted_is_default() {
        Ok(true) => {
            log::warn!(
                "Trigger set for deployment {expected_id} but booted {booted_id} is the default deployment; update was never finalized"
            );
            Some(BootState::UnfinalizedUpdate)
        }
        Ok(false) => {
            log::warn!(
                "GRUB kernel fallback detected: expected deployment {expected_id}, booted {booted_id}"
            );
            Some(BootState::GrubFallback)
        }
        Err(e) => {
            log::warn!("Cannot determine deployment order ({e}); skipping fallback handling");
            Some(BootState::Unknown)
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
    let mut state_unknown = false;

    if !container_mode {
        let boot_state = detect_grub_fallback().unwrap_or_else(|| {
            let journal = check_previous_rollback().unwrap_or(PreviousJournal::Unavailable);
            let secondary = match journal {
                PreviousJournal::Unavailable | PreviousJournal::NoRollback => {
                    secondary_rollback_indicators()
                }
                _ => false,
            };
            resolve_boot_state(None, journal, secondary)
        });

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
                disarm_grub_fallback_if_armed();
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
                disarm_grub_fallback_if_armed();
            }
            BootState::Unknown => {
                state_unknown = true;
                log::warn!("Boot state unknown; leaving grub vars for the next boot to re-check");
            }
            BootState::UnfinalizedUpdate => {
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

            if state_unknown {
                log::warn!("Boot state unknown; not marking boot as successful");
            } else if !container_mode {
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
                        // Leave a durable breadcrumb so the next boot can classify
                        // itself as PreviousRollback even if its journal is lost
                        // across the reboot boundary. The rollback boot disarms it
                        // once its healthchecks pass.
                        with_boot_rw(set_fallback).unwrap_or_else(|e| {
                            log::error!("Failed to re-arm GRUB fallback after rollback: {e}")
                        });
                        log::info!("Re-armed GRUB fallback as rollback breadcrumb");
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
    use super::{
        BootState, GreenbootConfig, PreviousJournal, breadcrumb_indicators, classify_fallback,
        classify_previous_journal, detect_grub_fallback, health_check, resolve_boot_state,
        strip_bash_comment,
    };
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
    use std::path::Path;
    use std::sync::Mutex;
    use tempfile::NamedTempFile;

    /// Serializes the `PATH` edits made by `with_stubs`.
    static PATH_LOCK: Mutex<()> = Mutex::new(());

    /// Runs `f` with stub executables (name, shell body) first on `PATH`.
    fn with_stubs<T>(bins: &[(&str, &str)], f: impl FnOnce() -> T) -> T {
        let _guard = PATH_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        for (name, body) in bins {
            let path = dir.path().join(name);
            fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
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
        assert_eq!(result, None);
    }

    #[test]
    fn mismatch_on_default_deployment_is_unfinalized_update() {
        let result = classify_fallback("new", "old", || Ok(true));
        assert_eq!(result, Some(BootState::UnfinalizedUpdate));
    }

    #[test]
    fn mismatch_on_non_default_deployment_is_real_fallback() {
        let result = classify_fallback("new", "old", || Ok(false));
        assert_eq!(result, Some(BootState::GrubFallback));
    }

    #[test]
    fn unknown_deployment_order_is_unknown_state() {
        let result = classify_fallback("new", "old", || anyhow::bail!("bootc status failed"));
        assert_eq!(result, Some(BootState::Unknown));
    }

    #[test]
    fn grub_fallback_detection() {
        // No recorded deployment ID: nothing to compare.
        with_stubs(&[("grub2-editenv", "printf ''")], || {
            assert_eq!(detect_grub_fallback(), None);
        });
        // Unreadable grubenv: the state is unknown.
        with_stubs(&[("grub2-editenv", "exit 1")], || {
            assert_eq!(detect_grub_fallback(), Some(BootState::Unknown));
        });

        // The booted ID only resolves on an ostree host (`/run/ostree-booted`),
        // which no stub can fake; elsewhere every case is Unknown.
        let ostree = Path::new("/run/ostree-booted").exists();
        for (recorded, rollback_queued, expected) in [
            ("sha256:booted", false, None),
            ("sha256:new", false, Some(BootState::UnfinalizedUpdate)),
            ("sha256:new", true, Some(BootState::GrubFallback)),
        ] {
            let grub = format!("printf '%s\\n' 'greenboot_next_deployment_id={recorded}'");
            let bootc = r#"printf '%s' '{"status":{"booted":{"image":{"imageDigest":"sha256:booted"}},"rollbackQueued":QUEUED}}'"#
                .replace("QUEUED", &rollback_queued.to_string());
            with_stubs(&[("grub2-editenv", &grub), ("bootc", &bootc)], || {
                let expected = if ostree {
                    expected
                } else {
                    Some(BootState::Unknown)
                };
                assert_eq!(
                    detect_grub_fallback(),
                    expected,
                    "{recorded} {rollback_queued}"
                );
            });
        }
    }

    #[test]
    fn clean_first_boot_is_normal_boot() {
        // No previous journal, no fallback indicators.
        let journal = classify_previous_journal(
            false,
            "Data from the specified boot (-1) is not available: No such boot ID in journal",
            "",
        );
        assert_eq!(journal, PreviousJournal::Unavailable);
        assert_eq!(
            resolve_boot_state(None, journal, false),
            BootState::NormalBoot
        );
    }

    #[test]
    fn readable_previous_journal_without_rollback_is_normal_boot() {
        let journal = classify_previous_journal(true, "", "greenboot[1]: health-check passed\n");
        assert_eq!(journal, PreviousJournal::NoRollback);
        assert_eq!(
            resolve_boot_state(None, journal, false),
            BootState::NormalBoot
        );
    }

    #[test]
    fn no_rollback_journal_with_breadcrumb_resolves_to_rollback_handling() {
        // Journal readable but shows no rollback (the verification boot's -1
        // resolved to an earlier boot after a clock step), while grubenv still
        // carries the fallback=1 breadcrumb the rollback path left. This must
        // not degrade to NormalBoot.
        let journal = classify_previous_journal(true, "", "greenboot[1]: health-check passed\n");
        assert_eq!(journal, PreviousJournal::NoRollback);
        assert_eq!(
            resolve_boot_state(None, journal, true),
            BootState::PreviousRollback
        );
        // Without indicators the readable journal is trusted as NormalBoot.
        assert_eq!(
            resolve_boot_state(None, journal, false),
            BootState::NormalBoot
        );
    }

    #[test]
    fn breadcrumb_indicators_distinguish_staged_from_rollback() {
        // fallback=1 with a staged deployment pending is not a rollback.
        assert!(!breadcrumb_indicators(true, true, false, false));
        // fallback=1 without a staged deployment is the rollback breadcrumb.
        assert!(breadcrumb_indicators(true, false, false, false));
        assert!(!breadcrumb_indicators(false, false, false, false));
        // The legacy trigger and a not-default deployment arm indicators
        // regardless of staging state.
        assert!(breadcrumb_indicators(false, true, true, false));
        assert!(breadcrumb_indicators(false, true, false, true));
    }

    #[test]
    fn previous_journal_with_rollback_successful_is_previous_rollback() {
        let journal = classify_previous_journal(true, "", "greenboot[1]: Rollback successful\n");
        assert_eq!(journal, PreviousJournal::RollbackConfirmed);
        assert_eq!(
            resolve_boot_state(None, journal, false),
            BootState::PreviousRollback
        );
        // Secondary indicators are irrelevant once the journal confirms the rollback.
        assert_eq!(
            resolve_boot_state(None, journal, true),
            BootState::PreviousRollback
        );
    }

    #[test]
    fn unavailable_journal_with_fallback_var_resolves_to_rollback_handling() {
        // The CI failure signature: journalctl cannot see boot -1, but grubenv
        // still carries fallback=1, so this must not degrade to NormalBoot.
        let journal = classify_previous_journal(
            false,
            "No journal boot entry found for the specified boot",
            "",
        );
        assert_eq!(journal, PreviousJournal::Unavailable);
        assert_eq!(
            resolve_boot_state(None, journal, true),
            BootState::PreviousRollback
        );
    }

    #[test]
    fn empty_journal_with_fallback_var_resolves_to_rollback_handling() {
        let journal = classify_previous_journal(true, "", "-- No entries --\n");
        assert_eq!(journal, PreviousJournal::Unavailable);
        assert_eq!(
            resolve_boot_state(None, journal, true),
            BootState::PreviousRollback
        );
    }

    #[test]
    fn unavailable_journal_without_fallback_vars_is_normal_boot() {
        let journal = classify_previous_journal(true, "", "   \n");
        assert_eq!(journal, PreviousJournal::Unavailable);
        assert_eq!(
            resolve_boot_state(None, journal, false),
            BootState::NormalBoot
        );
    }

    #[test]
    fn grub_fallback_state_wins_over_journal_and_secondary_indicators() {
        for journal in [
            PreviousJournal::RollbackConfirmed,
            PreviousJournal::NoRollback,
            PreviousJournal::Unavailable,
        ] {
            assert_eq!(
                resolve_boot_state(Some(BootState::GrubFallback), journal, true),
                BootState::GrubFallback
            );
        }
    }

    #[test]
    fn unfinalized_update_and_unknown_branches_are_preserved() {
        for journal in [
            PreviousJournal::RollbackConfirmed,
            PreviousJournal::NoRollback,
            PreviousJournal::Unavailable,
        ] {
            assert_eq!(
                resolve_boot_state(Some(BootState::UnfinalizedUpdate), journal, true),
                BootState::UnfinalizedUpdate
            );
            assert_eq!(
                resolve_boot_state(Some(BootState::Unknown), journal, true),
                BootState::Unknown
            );
        }
    }

    #[test]
    fn journalctl_failure_without_known_message_is_unavailable() {
        let journal = classify_previous_journal(false, "some unexpected error", "");
        assert_eq!(journal, PreviousJournal::Unavailable);
    }

    /// Covers the boot-state handling up to the first motd write, which fails
    /// for a non-root user and makes `health_check` return early.
    #[test]
    fn health_check_stops_when_the_motd_cannot_be_written() {
        // As root the motd write succeeds and health_check would go on to run
        // the real health checks and touch /boot, so skip.
        let status = fs::read_to_string("/proc/self/status").unwrap();
        let euid = status
            .lines()
            .find_map(|line| line.strip_prefix("Uid:"))
            .and_then(|ids| ids.split_whitespace().nth(1))
            .unwrap();
        if euid == "0" {
            return;
        }

        // An armed fallback with no previous rollback hits NormalBoot; an
        // empty grubenv with a rollback in the journal hits PreviousRollback.
        for (listing, journal) in [
            ("fallback=1", "printf ''"),
            ("", "printf 'greenboot[1]: Rollback successful\\n'"),
        ] {
            let grub = format!("printf '%s\\n' '{listing}'");
            let bins = [
                ("grub2-editenv", grub.as_str()),
                ("journalctl", journal),
                // Safety nets: never remount or reboot for real.
                ("mount", "exit 1"),
                ("systemctl", "exit 0"),
            ];
            with_stubs(&bins, || {
                let err = health_check().unwrap_err().to_string();
                assert!(err.contains("Error writing motd"), "{listing:?}: {err}");
            });
        }
    }
}
