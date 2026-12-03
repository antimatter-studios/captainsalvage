#!/usr/bin/env bash
# A busy FUSE mount must be detached before cleanup waits for its daemon.
set -euo pipefail
[ "$(uname -s)" = Linux ] || exit 0
cd "$(dirname "${BASH_SOURCE[0]}")/../.."
scratch="$(mktemp -d /var/tmp/captainsalvage-oracle.XXXXXX)"
trap 'rm -rf -- "$scratch"' EXIT
export ORACLE_TEST_SCRATCH="$scratch"
mkdir "$scratch/bin"
mkfifo "$scratch/daemon-fifo"

cat >"$scratch/bin/stub" <<'STUB'
#!/usr/bin/env bash
set -eu
scratch="$ORACLE_TEST_SCRATCH"
case "${0##*/}" in
    mktemp)
        mkdir "$scratch/work"
        printf '%s\n' "$scratch/work"
        ;;
    stat)
        test "$*" = '-f -c %T /var/tmp'
        echo ext2/ext3
        ;;
    modprobe) ;;
    bcachefs-ref)
        if [ "$1" = fusemount ]; then
            trap 'echo "daemon stopped" >>"$scratch/events"; exit 0' TERM
            exec 3<>"$scratch/daemon-fifo"
            touch "$scratch/mounted"
            read -r -u 3
        fi
        ;;
    mountpoint)
        test -f "$scratch/mounted"
        ;;
    fusermount3)
        echo "mount busy" >>"$scratch/events"
        exit 1
        ;;
    umount)
        test "$1" = -l
        echo "mount detached" >>"$scratch/events"
        rm "$scratch/mounted"
        ;;
esac
STUB
chmod +x "$scratch/bin/stub"
for tool in mktemp stat modprobe bcachefs-ref mountpoint fusermount3 umount; do
    ln -s stub "$scratch/bin/$tool"
done

status=0
FLTH_GUEST=1 PATH="$scratch/bin:$PATH" timeout --kill-after=1s 3s \
    bash validation/driver-format-oracle.sh bcachefs "$scratch/out" || status=$?
if [ "$status" -ne 1 ]; then
    echo "expected the busy unmount to fail promptly with status 1, got $status" >&2
    cat "$scratch/events" >&2
    exit 1
fi
diff -u - "$scratch/events" <<'EVENTS'
mount busy
mount busy
mount detached
daemon stopped
EVENTS
test ! -e "$scratch/mounted"
test ! -e "$scratch/work"
echo "driver-format-oracle: busy FUSE mount detached before waiting for the daemon"
