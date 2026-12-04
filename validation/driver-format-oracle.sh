#!/usr/bin/env bash
# Build a small tree with a reference formatter and report what an independent reader returns.
set -euo pipefail
here="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
# shellcheck source=validation/oracle-files.sh
source "$here/oracle-files.sh"
write_start="$(oracle_write_bytes)" || write_start=
format="$1"
out="$(oracle_output_dir "$2")"
mkdir -p "$out"
reference_root=
fuse_pid=
if [ "$format" = bcachefs ]; then
    reference_root="$oracle_bcachefs_root"
fi
work="$(mktemp -d "$reference_root/var/tmp/driveroracle.XXXXXX")"
mountpoint="$work/mount"
mkdir "$mountpoint"
image="$work/volume.img"

unmount() {
    if [ -n "$fuse_pid" ]; then
        fusermount3 -u "$mountpoint" || return
        # The pinned reference tool can exit nonzero while shutting down a read-only mount.
        wait "$fuse_pid" || true
        fuse_pid=
    else
        umount "$mountpoint"
    fi
}

cleanup() {
    if mountpoint -q "$mountpoint"; then
        if ! unmount && ! umount -l "$mountpoint"; then
            return 1
        fi
    fi
    if [ -n "$fuse_pid" ]; then
        kill "$fuse_pid" 2>/dev/null || true
        wait "$fuse_pid" || true
    fi
    oracle_cleanup_mount "$mountpoint" || return 1
    rm -rf "$work"
    oracle_report_writes "$format oracle" "$write_start"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM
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
    bcachefs)
        populate "$work/tree"
        ref_work="${work#"$reference_root"}"
        bcachefs-ref format -q --source="$ref_work/tree" "$ref_work/volume.img"
        bcachefs-ref fsck -n "$ref_work/volume.img"
        bcachefs-ref fusemount -f -o ro "$ref_work/volume.img" "$ref_work/mount" >"$work/fuse.log" 2>&1 &
        fuse_pid=$!
        deadline=$((SECONDS + 60))
        until mountpoint -q "$mountpoint"; do
            if ! kill -0 "$fuse_pid" 2>/dev/null || [ "$SECONDS" -ge "$deadline" ]; then
                cat "$work/fuse.log" >&2
                exit 1
            fi
            sleep 0.1
        done
        ;;
    *) echo "unknown oracle filesystem: $format" >&2; exit 2 ;;
esac
if [ "$format" != bcachefs ]; then
    mount -t "$format" -o loop,ro "$image" "$mountpoint"
fi
(
    cd "$mountpoint"
    find . -mindepth 1 -type d -printf 'd\t%P\n'
    while IFS= read -r -d '' file; do
        sum="$(sha256sum "$file")"
        printf 'f\t%s\t%s\t%s\n' "$(stat -c %s "$file")" "${sum%% *}" "${file#./}"
    done < <(find . -type f -print0)
) > "$out/kernel.tsv"
unmount
oracle_publish "$image" "$out/volume.img"
