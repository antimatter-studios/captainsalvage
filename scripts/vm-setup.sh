#!/usr/bin/env bash
# The Linux test VM's setup, run as root INSIDE the guest by fs-linux-test-harness once per
# boot. Installs ntfs-3g's tools, which validation/oracle.sh uses beside the kernel's ntfs3
# driver, and refuses a guest whose running kernel cannot load ntfs3. The ntfs3 run profile
# (run-profiles/ntfs3.toml) boots the kernel that has it. It also installs dosfstools, exfatprogs
# and mtools, which validation/fat-oracle.sh uses beside the kernel's vfat and exfat drivers, and
# refuses a guest whose kernel has neither. And squashfs-tools, which validation/squashfs-oracle.sh
# uses beside the kernel's squashfs driver, and refuses a guest whose kernel lacks that driver.
set -euo pipefail
# The harness sends this setup script as a temporary file and mounts the checkout at /repo.
# shellcheck source=validation/oracle-files.sh
source /repo/validation/oracle-files.sh
export DEBIAN_FRONTEND=noninteractive
running="$(uname -r)"
if ! modinfo -k "$running" ntfs3 >/dev/null 2>&1 || ! modprobe ntfs3; then
    echo "vm-setup: running kernel $running has no loadable ntfs3; select the ntfs3 run profile" >&2
    exit 1
fi
started=$SECONDS
# Two apt calls can read the compressed indexes directly.
apt=(apt-get -o Dir::Cache::pkgcache= -o Dir::Cache::srcpkgcache=)
oracle_measure "guest apt indexes" "${apt[@]}" -o Acquire::Languages=none -o Acquire::GzipIndexes=true update -qq
oracle_measure "guest oracle packages" "${apt[@]}" install -y -qq --no-install-recommends \
    ntfs-3g openssl python3 dosfstools exfatprogs mtools fdisk squashfs-tools e2fsprogs erofs-utils \
    xfsprogs btrfs-progs ca-certificates curl fuse3 mmdebstrap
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
echo "vm-setup: $running has ntfs3; $(ntfsfix --version 2>&1 | sed -n '1p')"

# The upstream package includes the same 1.39.7 FUSE reader. Extract it and
# its runtime dependencies into a Trixie chroot for the newer libc and RCU.
# The package stays in the test guest. The app does not link or ship it.
arch="$(dpkg --print-architecture)"
case "$arch" in
    amd64) sha256=0672c888755d1ee1a6665fc6d2874516db3cb94375faf75cc2cf086732d01894 ;;
    arm64) sha256=966899a127096ef33fd428df1b13c33d693f83c01d6b53d51e98c0b8cd3fb04f ;;
    *) echo "vm-setup: no pinned bcachefs oracle package for $arch" >&2; exit 1 ;;
esac
started=$SECONDS
write_start="$(oracle_write_bytes)" || write_start=
if [ ! -x "$oracle_bcachefs_root/usr/sbin/bcachefs" ]; then
    stage="$(mktemp -d /srv/captainsalvage-bcachefs.XXXXXX)"
    trap 'rm -rf -- "$stage"' EXIT
    chmod 0755 "$stage"
    deb="bcachefs-tools_${oracle_bcachefs_version}_${arch}.deb"
    curl -fsSL --retry 3 -o "$stage/$deb" "https://apt.bcachefs.org/trixie/pool/main/b/bcachefs-tools/$deb"
    printf '%s  %s\n' "$sha256" "$stage/$deb" | sha256sum --check
    # Libraries from the pinned package's Depends plus the FUSE mount helper.
    # Package-maintenance dependencies (debconf and Python) are unused here.
    libs=libaio1t64,libblkid1,libc6,libgcc-s1,libkeyutils1,liblz4-1,libsodium23
    libs+=,libudev1,libunwind8,liburcu8t64,libuuid1,libzstd1,zlib1g
    mmdebstrap --mode=root --variant=extract --format=directory --skip=chroot/mount \
        --hook-dir=/usr/share/mmdebstrap/hooks/merged-usr \
        --aptopt='Acquire::Languages "none"' \
        --aptopt='Acquire::GzipIndexes "true"' \
        --aptopt='Dir::Cache::pkgcache ""' --aptopt='Dir::Cache::srcpkgcache ""' \
        --include="$libs,fuse3" \
        trixie "$stage/root" https://deb.debian.org/debian
    dpkg-deb --extract "$stage/$deb" "$stage/root"
    mkdir -p "$stage/root"/{proc,sys,dev,var/tmp}
    chroot "$stage/root" /usr/sbin/bcachefs fusemount --help >/dev/null
    mv -T -- "$stage/root" "$oracle_bcachefs_root"
fi

cat > /usr/local/bin/bcachefs-ref <<WRAP
#!/usr/bin/env bash
set -euo pipefail
root=$oracle_bcachefs_root
for dir in proc sys dev; do
    mountpoint -q "\$root/\$dir" || mount --rbind "/\$dir" "\$root/\$dir"
done
exec chroot "\$root" /usr/sbin/bcachefs "\$@"
WRAP
chmod 0755 /usr/local/bin/bcachefs-ref
modprobe fuse || grep -qw fuse /proc/filesystems
bcachefs-ref version
oracle_report_writes "guest bcachefs reference setup" "$write_start"
echo "timed: bcachefs tools $((SECONDS - started)) s"
