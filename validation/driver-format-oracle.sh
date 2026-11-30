#!/usr/bin/env bash
# Build a small tree with the real formatter and report what the Linux kernel reads back.
set -euo pipefail
format="$1"
out="$2"
mkdir -p "$out"
work="$(mktemp -d /var/tmp/driveroracle.XXXXXX)"
mountpoint="$work/mount"
mkdir "$mountpoint"
image="$work/volume.img"
trap 'if mountpoint -q "$mountpoint"; then umount "$mountpoint"; fi; rm -rf "$work"' EXIT
modprobe loop || true
truncate -s 320M "$image"
populate() {
    local tree="$1"
    mkdir -p "$tree/manual"
    printf 'a note from the Linux writer\n' > "$tree/root.txt"
    seq 10000 > "$tree/manual/pages.txt"
    truncate -s 65536 "$tree/manual/sparse.bin"
    printf 'after the hole\n' | dd of="$tree/manual/sparse.bin" bs=1 seek=64000 conv=notrunc status=none
}

case "$format" in
    xfs)
        mkfs.xfs -f "$image"
        mount -t xfs -o loop "$image" "$mountpoint"
        populate "$mountpoint"
        umount "$mountpoint"
        ;;
    btrfs)
        populate "$work/tree"
        mkfs.btrfs -f --rootdir "$work/tree" "$image"
        ;;
    *) echo "unknown oracle filesystem: $format" >&2; exit 2 ;;
esac
mount -t "$format" -o loop,ro "$image" "$mountpoint"
(
    cd "$mountpoint"
    find . -mindepth 1 -type d -printf 'd\t%P\n'
    while IFS= read -r -d '' file; do
        sum="$(sha256sum "$file")"
        printf 'f\t%s\t%s\t%s\n' "$(stat -c %s "$file")" "${sum%% *}" "${file#./}"
    done < <(find . -type f -print0)
) > "$out/kernel.tsv"
umount "$mountpoint"
cp --sparse=always "$image" "$out/volume.img"
