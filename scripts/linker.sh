#!/bin/sh
# Linux linker wrapper (see .cargo/config.toml).
#
# Uses mold when it is installed, otherwise leaves the choice to rustc (which,
# since Rust 1.90, uses its bundled rust-lld on x86_64 Linux, else the system ld).
# Set T_ORG_NO_MOLD=1 to skip mold even when installed.
#
# -fuse-ld=mold goes *after* rustc's arguments: rustc passes its own -fuse-ld=lld
# and the last -fuse-ld wins.
if [ -z "$T_ORG_NO_MOLD" ] && command -v mold >/dev/null 2>&1; then
    if command -v clang >/dev/null 2>&1; then
        exec clang "$@" -fuse-ld=mold
    fi
    exec cc "$@" -fuse-ld=mold   # gcc >= 12.1 understands -fuse-ld=mold
fi
exec cc "$@"
