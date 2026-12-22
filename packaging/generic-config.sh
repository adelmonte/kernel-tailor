#!/bin/sh
# Cleans a distribution-style full configuration for data/generic.config:
# compiler and version lines (make writes its own) and names go.
grep -E '^CONFIG_|^# CONFIG_.* is not set$' "$1" |
    grep -vE '^CONFIG_(CC|GCC|CLANG|AS|LD|LLD|RUSTC|PAHOLE|BINDGEN|CC_VERSION|GCC_VERSION)_(VERSION|IS|HAS|CAN|LLVM|OPT|NO|TEXT)[A-Z0-9_]*=|^CONFIG_(DEFAULT_HOSTNAME|LOCALVERSION|BUILD_SALT|RUST_IS_AVAILABLE)='
