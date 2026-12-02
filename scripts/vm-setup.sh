#!/usr/bin/env bash
# The Linux test VM's setup, run as root INSIDE the guest by fs-linux-test-harness once per
# boot. Installs ntfs-3g's tools, which validation/oracle.sh uses beside the kernel's ntfs3
# driver, and refuses a guest whose running kernel cannot load ntfs3. The ntfs3 run profile
# (run-profiles/ntfs3.toml) boots the kernel that has it. It also installs dosfstools, exfatprogs
# and mtools, which validation/fat-oracle.sh uses beside the kernel's vfat and exfat drivers, and
# refuses a guest whose kernel has neither. And squashfs-tools, which validation/squashfs-oracle.sh
# uses beside the kernel's squashfs driver, and refuses a guest whose kernel lacks that driver.
set -euo pipefail
export DEBIAN_FRONTEND=noninteractive
running="$(uname -r)"
if ! modinfo -k "$running" ntfs3 >/dev/null 2>&1 || ! modprobe ntfs3; then
    echo "vm-setup: running kernel $running has no loadable ntfs3; select the ntfs3 run profile" >&2
    exit 1
fi
started=$SECONDS
apt-get update -qq
apt-get install -y -qq ntfs-3g openssl python3 dosfstools exfatprogs mtools fdisk squashfs-tools e2fsprogs erofs-utils xfsprogs btrfs-progs
echo "timed: oracle tools $((SECONDS - started)) s"
modprobe loop || true
modprobe vfat || true
modprobe exfat || true
modprobe squashfs || true
modprobe xfs || true
modprobe btrfs || true
for filesystem in vfat exfat squashfs xfs btrfs; do
    grep -qw "$filesystem" /proc/filesystems || { echo "vm-setup: running kernel $running has no $filesystem driver" >&2; exit 1; }
done
for tool in mkntfs ntfsfix ntfsls ntfscat ntfsinfo mkfs.fat fsck.fat mkfs.exfat fsck.exfat mcopy sfdisk mksquashfs unsquashfs mkfs.xfs mkfs.btrfs; do
    command -v "$tool" >/dev/null || { echo "vm-setup: $tool is missing after installing its package" >&2; exit 1; }
done
echo "vm-setup: $running has ntfs3; $(ntfsfix --version 2>&1 | head -1)"


# This guest has no bcachefs kernel driver. Reuse the pinned driver's independent userspace
# reference setup, which builds its FUSE reader inside a Debian 13 chroot in the guest.
apt-get install -y -qq ca-certificates curl
reference_setup="$(mktemp)"
trap 'rm -f "$reference_setup"' EXIT
curl -fsSL --retry 3 -o "$reference_setup" https://raw.githubusercontent.com/antimatter-studios/rust-fs-bcachefs/f0b9c463d3c84930f24f4ff47a221513d946345e/scripts/vm-setup.sh
printf '%s  %s\n' fabffc223fa2f8041b16ae1b5e3014f5b08c36cc9c8b74bddee64651b3e13fa6 "$reference_setup" | sha256sum --check
started=$SECONDS
bash "$reference_setup"
echo "timed: bcachefs tools, built from source $((SECONDS - started)) s"
modprobe fuse || true
