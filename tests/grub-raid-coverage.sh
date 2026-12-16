#!/usr/bin/env bash
# Cargo test runner for the GRUB RAID tests on a Linux host with loop devices.
set -eu
elevate=()
if (( EUID != 0 )); then
    elevate=(sudo --preserve-env=LLVM_PROFILE_FILE)
fi
exec "${elevate[@]}" unshare --mount --propagation private bash -s -- "$@" <<'FIXTURE'
set -euo pipefail

# All mounts and firmware variables belong to this test namespace. The FAT
# images and their automatically detached loop devices live only for this run.
mount -t tmpfs tmpfs /run
mount -t tmpfs tmpfs /sys/firmware
fixture=/run/greenboot-test
mkdir -p "$fixture"/{bin,esp,disk/by-partuuid} /sys/firmware/efi/efivars
truncate -s 16M "$fixture/boot.img"
mkfs.ext4 -q -F "$fixture/boot.img"
mount -o loop "$fixture/boot.img" /boot
mkdir -p /boot/grub2
cp grub2/08_greenboot.cfg /boot/grub2/grub.cfg
truncate -s 16M "$fixture/esp.img"
mkfs.fat "$fixture/esp.img"
mount -o loop "$fixture/esp.img" "$fixture/esp"
mount -o remount,ro "$fixture/esp"
device=$(findmnt -n -o SOURCE --mountpoint "$fixture/esp")
uuid=$(cat /proc/sys/kernel/random/uuid)
ln -s "$device" "$fixture/disk/by-partuuid/$uuid"
mount --bind "$fixture/disk" /dev/disk
{
    printf '\006\000\000\000'
    printf '%s\0' "$uuid" | iconv -f UTF-8 -t UTF-16LE
} > /sys/firmware/efi/efivars/LoaderDevicePartUUID-4a67b082-0a4c-41cf-b6c7-440b29bb8c4f

# Expose md/level for the scratch /boot device without changing host arrays.
mount -t tmpfs tmpfs /sys/dev/block
sys_device=/sys/dev/block/$(stat -c '%Hd:%Ld' /boot/grub2)
mkdir -p "$sys_device/md"
echo raid1 > "$sys_device/md/level"
if ! command -v grub2-editenv >/dev/null; then
    ln -s "$(command -v grub-editenv)" "$fixture/bin/grub2-editenv"
fi
export PATH="$fixture/bin:$PATH" GREENBOOT_TEST_ESP="$fixture/esp" GREENBOOT_TEST_MD_LEVEL="$sys_device/md/level"
grub2-editenv /boot/grub2/grubenv create
grub2-editenv /boot/grub2/grubenv set greenboot_test_fixture=1
exec "$@"
FIXTURE
