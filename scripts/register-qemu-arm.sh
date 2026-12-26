#!/usr/bin/env bash
# Lets this Linux machine start 32-bit ARM executables through QEMU, until it
# restarts. The scripts need it for armhf, because the tests start pc88air
# themselves. Ubuntu's qemu-user-static does not register 32-bit ARM on arm64,
# because some arm64 CPUs run it natively.
#
#   sudo scripts/register-qemu-arm.sh
set -euo pipefail

registry=/proc/sys/fs/binfmt_misc
[ -e "$registry/register" ] || mount -t binfmt_misc binfmt_misc "$registry"
[ ! -e "$registry/qemu-arm" ] || exit 0
# 32-bit little-endian ELF executables for ARM. The mask skips the ELF padding.
# F keeps QEMU open, so it works in containers.
printf '%s' ':qemu-arm:M::\x7fELF\x01\x01\x01\x00\x00\x00\x00\x00\x00\x00\x00\x00\x02\x00\x28\x00:\xff\xff\xff\xff\xff\xff\xff\x00\x00\x00\x00\x00\x00\x00\x00\x00\xfe\xff\xff\xff:/usr/bin/qemu-arm-static:F' \
    >"$registry/register"
