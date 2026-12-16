// SPDX-License-Identifier: BSD-3-Clause

use anyhow::{Context, Result, bail, ensure};
use nix::errno::Errno;
use nix::fcntl::{Flock, FlockArg};
use nix::mount::{MntFlags, MsFlags, mount, umount2};
use nix::sys::stat::{major, minor};
use nix::unistd::{mkdtemp, syncfs};
use std::fs::{self, File};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use tempfile::NamedTempFile;

const ESP_ENV: &str = "/EFI/greenboot/${greenboot_raid1_id}/grubenv";
const INSTALL_ID: &str = "greenboot_raid1_id";
const LOADER_PART_UUID: &str = "LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";
const EFI_GLOBAL: &str = "8be4df61-93ca-11d2-aa0d-00e098032b8c";

#[derive(PartialEq, Eq)]
pub(super) enum Access {
    Read,
    Write,
}

pub(super) fn with_counter_env<T>(
    legacy_path: &str,
    access: Access,
    op: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    let legacy = Path::new(legacy_path);
    if !Path::new("/sys/firmware/efi").try_exists()? {
        return op(legacy_path);
    }
    let grub_dir = legacy.parent().context("Missing GRUB directory")?;
    let dev = match fs::metadata(grub_dir) {
        Ok(meta) => meta.dev(),
        Err(e) if e.kind() == ErrorKind::NotFound => return op(legacy_path),
        Err(e) => return Err(e).with_context(|| format!("Reading {}", grub_dir.display())),
    };
    let sys_device = PathBuf::from(format!("/sys/dev/block/{}:{}", major(dev), minor(dev)));
    if !is_raid1(&sys_device)? || !has_esp_config(&grub_dir.join("grub.cfg"))? {
        return op(legacy_path);
    }

    // Serialize initial enrollment with readers, even when the ESP has no state yet.
    let _installation_lock = Flock::lock(File::open(grub_dir)?, FlockArg::LockExclusive)
        .map_err(|(_, e)| e)
        .context("Locking the Greenboot installation")?;
    let vars = if legacy.try_exists()? {
        edit_env(legacy, "list", &[])?
    } else {
        String::new()
    };
    let id = installation_id(&vars);
    if id.is_none() && access == Access::Read {
        return op(legacy_path);
    }
    let uuid = booted_uuid(Path::new("/sys/firmware/efi/efivars"))?;
    let device = Path::new("/dev/disk/by-partuuid").join(uuid);
    // Hold the device lock across mounting and restoring the shared superblock.
    let dev = File::open(&device).with_context(|| format!("Opening {}", device.display()))?;
    let _lock = Flock::lock(dev, FlockArg::LockExclusive)
        .map_err(|(_, e)| e)
        .context("Locking the booted ESP")?;
    let mut esp = EspMount::open(&device)?;
    let result = with_installation_env(&esp.point, legacy_path, &vars, id, access, op)?;
    esp.restore_read_only()?;
    Ok(result)
}

fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, b)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_digit() || (b'a'..=b'f').contains(&b)
            }
        })
}

fn installation_id(vars: &str) -> Option<&str> {
    let id = vars
        .lines()
        .find_map(|line| line.strip_prefix("greenboot_raid1_id="))?;
    valid_id(id).then_some(id)
}

fn with_installation_env<T>(
    esp: &Path,
    legacy: &str,
    vars: &str,
    saved_id: Option<&str>,
    access: Access,
    op: impl FnOnce(&str) -> Result<T>,
) -> Result<T> {
    let new_id;
    let id = match saved_id {
        Some(id) => id,
        None => {
            new_id = fs::read_to_string("/proc/sys/kernel/random/uuid")?;
            new_id.trim_end()
        }
    };
    ensure!(valid_id(id), "Invalid {INSTALL_ID}");
    let base = esp.join("EFI/greenboot");
    let env = base.join(id).join("grubenv");
    if access == Access::Read {
        // GRUB used its original environment if this ESP has not been initialized.
        return if env.try_exists()? {
            op(env.to_str().context("Invalid ESP mount path")?)
        } else {
            op(legacy)
        };
    }

    let pending = if saved_id.is_none() {
        fs::create_dir_all(&base)?;
        Some(
            tempfile::Builder::new()
                .prefix(id)
                .rand_bytes(0)
                .tempdir_in(&base)?,
        )
    } else {
        None
    };
    initialize_env(&env, vars)?;
    let result = op(env.to_str().context("Invalid ESP mount path")?)?;
    syncfs(File::open(esp)?).context("Syncing the Greenboot ESP environment")?;
    if let Some(pending) = pending {
        let published = super::set_grub_str_var(INSTALL_ID, id, legacy);
        // A sync error may be reported after the marker has already been written.
        // Keep the directory whenever we cannot confirm the ID is unpublished.
        if published.is_ok()
            || !matches!(super::get_grub_str_var(INSTALL_ID, legacy), Ok(found) if found.as_deref() != Some(id))
        {
            let _ = pending.keep();
        }
        published?;
        syncfs(File::open(legacy)?).context("Syncing the Greenboot RAID1 installation ID")?;
    }
    Ok(result)
}

fn is_raid1(sys_device: &Path) -> Result<bool> {
    // An md array can contain a partition table. Its level is then on the parent disk.
    let level = if sys_device.join("partition").try_exists()? {
        sys_device.join("../md/level")
    } else {
        sys_device.join("md/level")
    };
    match fs::read_to_string(&level) {
        Ok(level) => Ok(level.trim() == "raid1"),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Reading {}", level.display())),
    }
}

fn has_esp_config(config: &Path) -> Result<bool> {
    // An upgrade may still be using an older bootupd-generated grub.cfg.
    match fs::read_to_string(config) {
        Ok(contents) => Ok(contents.contains(ESP_ENV)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("Reading {}", config.display())),
    }
}

fn partition_uuid(raw: &[u8]) -> Result<String> {
    // efivarfs prefixes the NUL-terminated EFI CHAR16 string with four attribute bytes.
    ensure!(
        raw.len() == 4 + 36 * 2 + 2 && raw.ends_with(&[0, 0]),
        "Invalid LoaderDevicePartUUID length"
    );
    let mut uuid = String::with_capacity(36);
    for pair in raw[4..raw.len() - 2].as_chunks::<2>().0 {
        ensure!(pair[1] == 0, "Invalid LoaderDevicePartUUID");
        uuid.push(char::from(pair[0].to_ascii_lowercase()));
    }
    ensure!(valid_id(&uuid), "Invalid LoaderDevicePartUUID");
    Ok(uuid)
}

fn booted_uuid(efivars: &Path) -> Result<String> {
    match fs::read(efivars.join(LOADER_PART_UUID)) {
        Ok(raw) => return partition_uuid(&raw),
        Err(e) if e.kind() == ErrorKind::NotFound => {}
        Err(e) => return Err(e).context("Reading LoaderDevicePartUUID"),
    }
    // Some signed GRUB builds omit the Boot Loader Interface module. Consult
    // the firmware's selected boot entry for a directly loaded EFI application.
    let current = fs::read(efivars.join(format!("BootCurrent-{EFI_GLOBAL}")))
        .context("Reading BootCurrent to identify the booted ESP")?;
    ensure!(current.len() == 6, "Invalid EFI BootCurrent");
    let entry = u16::from_le_bytes([current[4], current[5]]);
    let name = format!("Boot{entry:04X}");
    let option = fs::read(efivars.join(format!("{name}-{EFI_GLOBAL}")))
        .with_context(|| format!("Reading EFI {name}"))?;
    load_option_uuid(&option).with_context(|| format!("Identifying the ESP in EFI {name}"))
}

fn load_option_uuid(raw: &[u8]) -> Result<String> {
    // Four efivarfs attribute bytes, then EFI_LOAD_OPTION's attributes,
    // FilePathListLength and NUL-terminated CHAR16 description.
    ensure!(raw.len() >= 12, "Truncated EFI load option");
    let length = usize::from(u16::from_le_bytes([raw[8], raw[9]]));
    let description = raw[10..]
        .as_chunks::<2>()
        .0
        .iter()
        .position(|c| *c == [0, 0])
        .context("Unterminated EFI load option description")?;
    let start = 10 + (description + 1) * 2;
    let mut path = raw
        .get(start..start + length)
        .context("Truncated EFI device path")?;
    let mut guid = None;
    while path.len() >= 4 {
        let len = usize::from(u16::from_le_bytes([path[2], path[3]]));
        ensure!(
            len >= 4 && len <= path.len(),
            "Invalid EFI device path node"
        );
        let (node, rest) = path.split_at(len);
        path = rest;
        match (node[0], node[1]) {
            // Hardware, ACPI and local storage transport nodes before HD().
            (1 | 2, _) | (3, 1..=6 | 15..=18 | 21..=23 | 25 | 26 | 29 | 32) if guid.is_none() => {}
            // MEDIA_HARDDRIVE_DP: GPT partition, GUID signature.
            (4, 1) if guid.is_none() && len == 42 && node[40..] == [2, 2] => {
                guid = Some(&node[24..40]);
            }
            (4, 4)
                if guid.is_some()
                    && len >= 6
                    && len.is_multiple_of(2)
                    && node.ends_with(&[0, 0]) => {}
            (0x7f, 0xff) if len == 4 && path.is_empty() => {
                let g = guid.context("EFI boot entry has no GPT partition")?;
                // EFI_GUID's first three fields are little-endian integers.
                let a = u32::from_le_bytes(g[..4].try_into()?);
                let b = u16::from_le_bytes(g[4..6].try_into()?);
                let c = u16::from_le_bytes(g[6..8].try_into()?);
                let tail = u64::from_be_bytes(g[8..].try_into()?);
                return Ok(format!(
                    "{a:08x}-{b:04x}-{c:04x}-{:04x}-{:012x}",
                    tail >> 48,
                    tail & 0xffff_ffff_ffff
                ));
            }
            _ => bail!("Unsupported or ambiguous EFI boot device path"),
        }
    }
    bail!("Unterminated EFI boot device path")
}

struct EspMount {
    point: PathBuf,
    was_read_only: bool,
}

impl EspMount {
    const FLAGS: MsFlags = MsFlags::MS_NOSUID
        .union(MsFlags::MS_NODEV)
        .union(MsFlags::MS_NOEXEC);

    fn open(device: &Path) -> Result<Self> {
        let point = mkdtemp("/run/greenboot-esp-XXXXXX")?;
        let attach = |extra| {
            mount(
                Some(device),
                &point,
                Some("vfat"),
                Self::FLAGS | extra,
                Some("umask=0077"),
            )
        };
        // A read-only VFAT superblock rejects a second read-write mount with
        // EBUSY. Attach it read-only first, then remount our own mount point.
        let mode = match attach(MsFlags::empty()) {
            Err(Errno::EBUSY) => attach(MsFlags::MS_RDONLY).map(|()| true),
            result => result.map(|()| false),
        };
        let was_read_only = match mode {
            Ok(read_only) => read_only,
            Err(e) => {
                fs::remove_dir(&point)?;
                return Err(e).with_context(|| format!("Mounting booted ESP {}", device.display()));
            }
        };
        let mut esp = Self {
            point,
            was_read_only: false,
        };
        if was_read_only {
            esp.make_writable()?;
        }
        Ok(esp)
    }

    fn remount(&self, mode: MsFlags) -> nix::Result<()> {
        mount(
            None::<&str>,
            &self.point,
            None::<&str>,
            Self::FLAGS | MsFlags::MS_REMOUNT | mode,
            None::<&str>,
        )
    }

    fn make_writable(&mut self) -> Result<()> {
        self.remount(MsFlags::empty())
            .context("Remounting booted ESP read-write")?;
        self.was_read_only = true;
        Ok(())
    }

    fn restore_read_only(&mut self) -> Result<()> {
        if self.was_read_only {
            self.remount(MsFlags::MS_RDONLY)
                .context("Restoring booted ESP to read-only")?;
            self.was_read_only = false;
        }
        Ok(())
    }
}

impl Drop for EspMount {
    fn drop(&mut self) {
        if let Err(e) = self.restore_read_only() {
            log::error!(
                "Cannot restore read-only ESP at {}: {e:#}",
                self.point.display()
            );
        }
        if let Err(e) = umount2(&self.point, MntFlags::MNT_DETACH) {
            log::error!("Cannot unmount ESP at {}: {e}", self.point.display());
        } else if let Err(e) = fs::remove_dir(&self.point) {
            log::warn!(
                "Cannot remove ESP mount point {}: {e}",
                self.point.display()
            );
        }
    }
}

fn initialize_env(env: &Path, vars: &str) -> Result<()> {
    if env.try_exists()? {
        return Ok(());
    }
    let dir = env.parent().context("Missing ESP environment directory")?;
    fs::create_dir_all(dir)?;
    let tmp = NamedTempFile::new_in(dir)?.into_temp_path();
    edit_env(&tmp, "create", &[])?;
    let values: Vec<_> = vars
        .lines()
        .filter(|line| line.starts_with("boot_counter=") || line.starts_with("boot_success="))
        .collect();
    if !values.is_empty() {
        edit_env(&tmp, "set", &values)?;
    }
    File::open(&tmp)?.sync_all()?;
    match tmp.persist_noclobber(env) {
        Ok(()) => {}
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e.into()),
    }
    // Flush the environment and new directory entries before a caller can request a reboot.
    syncfs(File::open(dir)?)?;
    Ok(())
}

fn edit_env(file: &Path, command: &str, args: &[&str]) -> Result<String> {
    let out = Command::new("grub2-editenv")
        .arg(file)
        .arg(command)
        .args(args)
        .output()?;
    ensure!(
        out.status.success(),
        "grub2-editenv {command} {}: {}",
        file.display(),
        String::from_utf8_lossy(&out.stderr)
    );
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires the private boot filesystem and VFAT image in tests/grub-raid-coverage.sh"]
    fn counter_operations_preserve_the_installation_id() -> Result<()> {
        use crate::grub::{
            GRUB_PATH, get_boot_counter, get_grub_str_var, set_boot_counter, set_boot_status,
            set_next_deployment_id, unset_boot_counter, unset_next_deployment_id,
        };

        // The runner exports this only after mounting its scratch /boot and private sysfs fixtures.
        let esp = PathBuf::from(
            std::env::var_os("GREENBOOT_TEST_ESP").context("Missing RAID test fixture")?,
        );
        let legacy = Path::new(GRUB_PATH);
        ensure!(
            get_grub_str_var("greenboot_test_fixture", GRUB_PATH)?.as_deref() == Some("1"),
            "Expected the scratch /boot grubenv"
        );
        edit_env(
            legacy,
            "set",
            &["boot_counter=3", "boot_success=0", "unrelated=keep"],
        )?;
        assert_eq!(get_boot_counter()?, Some(3));
        assert!(installation_id(&edit_env(legacy, "list", &[])?).is_none());

        set_boot_status(false)?;
        let original = edit_env(legacy, "list", &[])?;
        let id = installation_id(&original).context("First write did not record an ID")?;
        let selected = esp.join("EFI/greenboot").join(id).join("grubenv");
        let values = edit_env(&selected, "list", &[])?;
        assert_eq!(values.lines().count(), 2);
        assert!(values.lines().any(|v| v == "boot_counter=3"));
        assert!(values.lines().any(|v| v == "boot_success=0"));

        // A failed operation must restore the ESP's original read-only superblock, too.
        assert_eq!(
            set_boot_counter(9).unwrap_err().to_string(),
            "already set boot_counter=3"
        );
        let mounts = fs::read_to_string("/proc/self/mountinfo")?;
        let mount = mounts
            .lines()
            .find(|line| line.split_whitespace().nth(4) == esp.to_str())
            .context("Missing original ESP mount")?;
        let super_options = mount.split_whitespace().last().unwrap();
        assert!(
            super_options.split(',').any(|option| option == "ro"),
            "{mount}"
        );
        assert!(!mounts.contains("/run/greenboot-esp-"));

        set_next_deployment_id("first-update")?;
        set_boot_status(true)?;
        unset_next_deployment_id()?;
        assert_eq!(get_boot_counter()?, None);
        assert_eq!(edit_env(&selected, "list", &[])?.trim(), "boot_success=1");
        set_next_deployment_id("second-update")?;
        set_boot_status(false)?;
        set_boot_counter(5)?;
        assert_eq!(get_boot_counter()?, Some(5));
        assert!(
            edit_env(&selected, "list", &[])?
                .lines()
                .any(|v| v == "boot_counter=5")
        );
        unset_boot_counter()?;
        unset_next_deployment_id()?;
        assert_eq!(get_boot_counter()?, None);
        assert_eq!(edit_env(legacy, "list", &[])?, original);

        // A plain /boot uses the original environment even with a previously recorded ID.
        fs::remove_file(
            std::env::var_os("GREENBOOT_TEST_MD_LEVEL").context("Missing md fixture")?,
        )?;
        assert_eq!(get_boot_counter()?, Some(3));
        set_boot_status(true)?;
        assert_eq!(get_boot_counter()?, None);
        assert_eq!(
            get_grub_str_var("boot_success", GRUB_PATH)?.as_deref(),
            Some("1")
        );
        assert_eq!(edit_env(&selected, "list", &[])?.trim(), "boot_success=0");
        Ok(())
    }

    #[test]
    fn booted_esp_uuid_uses_the_efi_string() {
        let uuid = "0BADF00D-BEEF-4000-90AA-ABCDEF012345";
        let mut var = vec![6, 0, 0, 0];
        for word in uuid.encode_utf16().chain([0]) {
            var.extend_from_slice(&word.to_le_bytes());
        }
        assert_eq!(partition_uuid(&var).unwrap(), uuid.to_ascii_lowercase());
        assert!(partition_uuid(&var[1..]).is_err());
        var[4] = b'/';
        assert!(partition_uuid(&var).is_err());
    }

    #[test]
    fn resolves_direct_gpt_bootcurrent_when_bli_is_absent() {
        let vars = tempfile::tempdir().unwrap();
        fs::write(
            vars.path().join(format!("BootCurrent-{EFI_GLOBAL}")),
            [6, 0, 0, 0, 42, 0],
        )
        .unwrap();
        let boot_option = vars.path().join(format!("Boot002A-{EFI_GLOBAL}"));
        let mut hd = vec![0; 42];
        hd[..4].copy_from_slice(&[4, 1, 42, 0]);
        hd[24..40].copy_from_slice(&[
            0x0d, 0xf0, 0xad, 0x0b, 0xef, 0xbe, 0, 0x40, 0x90, 0xaa, 0xab, 0xcd, 0xef, 0x01, 0x23,
            0x45,
        ]);
        hd[40..].copy_from_slice(&[2, 2]);
        let end = [0x7f, 0xff, 4, 0];
        let write_option = |path: &[u8]| {
            let mut option = vec![6, 0, 0, 0, 1, 0, 0, 0];
            option.extend_from_slice(&(path.len() as u16).to_le_bytes());
            option.extend_from_slice(&[b'F', 0, 0, 0]);
            option.extend_from_slice(path);
            fs::write(&boot_option, option).unwrap();
        };
        let mut image = vec![4, 4, 0, 0];
        for word in r"\EFI\fedora\shimx64.efi".encode_utf16().chain([0]) {
            image.extend_from_slice(&word.to_le_bytes());
        }
        let image_len = (image.len() as u16).to_le_bytes();
        image[2..4].copy_from_slice(&image_len);
        write_option(&[hd.as_slice(), &image, &end].concat());
        assert_eq!(
            booted_uuid(vars.path()).unwrap(),
            "0badf00d-beef-4000-90aa-abcdef012345"
        );
        // A malformed BLI variable must not select a different firmware device.
        fs::write(vars.path().join(LOADER_PART_UUID), b"bad").unwrap();
        assert!(booted_uuid(vars.path()).is_err());
        fs::remove_file(vars.path().join(LOADER_PART_UUID)).unwrap();

        for invalid in [
            [hd.as_slice(), &hd, &end].concat(), // Multiple GPT partitions.
            [hd.as_slice(), &[0x7f, 1, 4, 0], &hd, &end].concat(), // Multiple paths.
            [&[3, 0x0b, 4, 0][..], &hd, &end].concat(), // Network boot.
            end.to_vec(),                        // No HD() node.
            hd[..30].to_vec(),                   // Truncated node.
        ] {
            write_option(&invalid);
            assert!(booted_uuid(vars.path()).is_err());
        }
    }

    #[test]
    fn selects_only_raid1_arrays_and_their_partitions() {
        let dir = tempfile::tempdir().unwrap();
        let disk = dir.path();
        assert!(!is_raid1(disk).unwrap());
        fs::create_dir(disk.join("md")).unwrap();
        fs::write(disk.join("md/level"), "raid0\n").unwrap();
        assert!(!is_raid1(disk).unwrap());
        fs::write(disk.join("md/level"), "raid1\n").unwrap();
        assert!(is_raid1(disk).unwrap());
        let part = disk.join("md0p1");
        fs::create_dir(&part).unwrap();
        fs::write(part.join("partition"), "1").unwrap();
        assert!(is_raid1(&part).unwrap());
    }

    #[test]
    fn waits_for_deployed_grub_config_before_switching_storage() {
        let dir = tempfile::tempdir().unwrap();
        let config = dir.path().join("grub.cfg");
        assert!(!has_esp_config(&config).unwrap());
        fs::write(&config, "save_env boot_counter\n").unwrap();
        assert!(!has_esp_config(&config).unwrap());
        fs::write(&config, "load_env -f /EFI/greenboot/grubenv\n").unwrap();
        assert!(!has_esp_config(&config).unwrap());
        fs::write(&config, include_str!("../../../grub2/08_greenboot.cfg")).unwrap();
        assert!(has_esp_config(&config).unwrap());
    }

    #[test]
    fn enrolls_after_writing_the_esp_and_preserves_its_countdown() -> Result<()> {
        let tmp = tempfile::tempdir().unwrap();
        let legacy = tmp.path().join("grubenv");
        let legacy = legacy.to_str().unwrap();
        edit_env(Path::new(legacy), "create", &[])?;
        edit_env(
            Path::new(legacy),
            "set",
            &["boot_counter=3", "boot_success=0", "unrelated=keep"],
        )?;
        let vars = edit_env(Path::new(legacy), "list", &[])?;
        let stale = tmp.path().join("EFI/greenboot/grubenv");
        fs::create_dir_all(stale.parent().unwrap())?;
        fs::write(&stale, b"another installation")?;
        with_installation_env(tmp.path(), legacy, &vars, None, Access::Write, |path| {
            assert_eq!(super::super::get_grub_str_var(INSTALL_ID, legacy)?, None);
            let values = edit_env(Path::new(path), "list", &[])?;
            assert_eq!(values.lines().count(), 2);
            assert!(values.lines().any(|v| v == "boot_success=0"));
            assert!(values.lines().any(|v| v == "boot_counter=3"));
            edit_env(Path::new(path), "set", &["boot_counter=2"])
        })?;
        let id = super::super::get_grub_str_var(INSTALL_ID, legacy)?.unwrap();
        let expected = tmp.path().join("EFI/greenboot").join(&id).join("grubenv");
        let count =
            with_installation_env(tmp.path(), legacy, &vars, Some(&id), Access::Read, |path| {
                assert_eq!(Path::new(path), expected);
                super::super::get_boot_counter_at(path)
            })?;
        assert_eq!(count, Some(2));
        assert_eq!(fs::read(stale)?, b"another installation");
        Ok(())
    }

    #[test]
    fn failed_enrollment_keeps_the_original_environment() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let legacy = tmp.path().join("grubenv");
        let legacy = legacy.to_str().unwrap();
        edit_env(Path::new(legacy), "create", &[])?;
        let failure = with_installation_env(
            tmp.path(),
            legacy,
            "",
            None,
            Access::Write,
            |_| -> Result<()> { bail!("Failed operation") },
        );
        assert_eq!(failure.unwrap_err().to_string(), "Failed operation");
        assert_eq!(super::super::get_grub_str_var(INSTALL_ID, legacy)?, None);
        assert_eq!(fs::read_dir(tmp.path().join("EFI/greenboot"))?.count(), 0);
        let invalid = with_installation_env(
            tmp.path(),
            legacy,
            "",
            Some("../../other"),
            Access::Read,
            |_| -> Result<()> { panic!("invalid path used") },
        );
        assert!(invalid.is_err());
        assert_eq!(installation_id("greenboot_raid1_id=../../other"), None);
        Ok(())
    }

    #[test]
    fn replacement_esp_reuses_the_id_and_seeds_from_the_original_env() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let legacy = tmp.path().join("grubenv");
        let id = "5ec2e934-3e71-404c-a992-01cce019f008";
        edit_env(&legacy, "create", &[])?;
        edit_env(
            &legacy,
            "set",
            &[&format!("{INSTALL_ID}={id}"), "boot_counter=3"],
        )?;
        let vars = edit_env(&legacy, "list", &[])?;
        let legacy = legacy.to_str().unwrap();
        let saved_id = installation_id(&vars);
        let esp = tmp.path().join("replacement");
        let before = with_installation_env(&esp, legacy, &vars, saved_id, Access::Read, |path| {
            assert_eq!(path, legacy);
            super::super::get_boot_counter_at(path)
        })?;
        assert_eq!(before, Some(3));
        assert!(!esp.exists());

        with_installation_env(&esp, legacy, &vars, saved_id, Access::Write, |path| {
            super::super::set_boot_status_at(true, path)
        })?;
        let selected = esp.join("EFI/greenboot").join(id).join("grubenv");
        assert_eq!(edit_env(&selected, "list", &[])?.trim(), "boot_success=1");
        assert_eq!(edit_env(Path::new(legacy), "list", &[])?, vars);
        Ok(())
    }

    #[test]
    fn full_original_env_does_not_publish_a_dangling_installation() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let legacy = tmp.path().join("grubenv");
        edit_env(&legacy, "create", &[])?;
        // Leave enough room for the existing keys, but too little for a UUID.
        let block = fs::read(&legacy)?;
        let padding = block.iter().rev().take_while(|&&b| b == b'#').count();
        let filler = format!(
            "reserved={}",
            "x".repeat(padding.checked_sub(20).context("Missing grubenv padding")?)
        );
        edit_env(&legacy, "set", &[&filler])?;
        let vars = edit_env(&legacy, "list", &[])?;
        let result = with_installation_env(
            tmp.path(),
            legacy.to_str().unwrap(),
            &vars,
            None,
            Access::Write,
            |path| super::super::set_boot_status_at(false, path),
        );
        assert_eq!(
            result.unwrap_err().to_string(),
            format!("Failed to set grubenv key: {INSTALL_ID}")
        );
        assert_eq!(edit_env(&legacy, "list", &[])?, vars);
        assert_eq!(fs::read_dir(tmp.path().join("EFI/greenboot"))?.count(), 0);
        Ok(())
    }
}
