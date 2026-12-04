# shellcheck shell=bash
# Shared file operations for the Linux oracle scripts.

# Use a fresh runtime when the pinned package changes.
oracle_bcachefs_version=1.39.7
# shellcheck disable=SC2034 # Used by the guest setup and driver-format oracle.
oracle_bcachefs_root=/srv/captainsalvage-bcachefs-$oracle_bcachefs_version

# A harness session binds the guest's own disk at /var/tmp. Only the host-side
# entry points need to carry images across the virtiofs share.
oracle_output_dir() {
    local path
    path="$(realpath -m -- "$1")" || return
    case "$path" in
        /share/*) ;;
        /var/tmp/captainsalvage-oracle.*/*)
            [ "${FLTH_GUEST:-}" = 1 ] || return 1
            case "$(stat -f -c %T /var/tmp)" in
                ext2/ext3 | xfs | btrfs) ;;
                *) echo "oracle: /var/tmp must be disk-backed" >&2; return 1 ;;
            esac
            ;;
        *) echo "oracle: unexpected output path: $path" >&2; return 1 ;;
    esac
    printf '%s\n' "$path"
}

oracle_copy() {
    # "always" with auto reflink only attempts clones on some coreutils versions.
    if ! cp --reflink=always -- "$1" "$2" 2>/dev/null; then
        rm -f -- "$2"
        cp --reflink=never --sparse=always -- "$1" "$2"
    fi
}

oracle_publish() {
    if [ "$(stat -c %d -- "$1")" = "$(stat -c %d -- "$(dirname -- "$2")")" ]; then
        mv -- "$1" "$2"
    else
        oracle_copy "$1" "$2"
        rm -- "$1"
    fi
}

oracle_cleanup_mount() {
    if mountpoint -q "$1"; then
        umount "$1" || umount -l "$1"
    fi
}

# The kernel charges waited-for child I/O to this shell. Guest process counters
# are distinct from the runner's cgroup and from writes issued by kernel threads.
oracle_write_bytes() {
    local name bytes
    while read -r name bytes; do
        if [ "$name" = write_bytes: ]; then
            printf '%s\n' "$bytes"
            return
        fi
    done <"/proc/$$/io"
    return 1
}

oracle_report_writes() {
    local phase="$1" before="$2" after
    after="$(oracle_write_bytes)" || return 0
    [ -n "$before" ] || return 0
    printf 'oracle: %s process write_bytes=%s\n' "$phase" "$((after - before))" >&2
}

oracle_measure() {
    local phase="$1" before status=0
    shift
    before="$(oracle_write_bytes)" || before=
    "$@" || status=$?
    oracle_report_writes "$phase" "$before"
    return "$status"
}
