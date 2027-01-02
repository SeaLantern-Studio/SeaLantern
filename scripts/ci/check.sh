#!/usr/bin/env bash

set -euo pipefail

check_frontend() {
    pnpm run fmt:check
    pnpm run lint
    pnpm run build:check
}

test_backend() {
    cargo test -p sealantern-application
    # 仅 core 的部分测试依赖本机环境。
    RUSTFLAGS="--cfg ci_skip_validation" cargo test -p sealantern-core --lib
    cargo test -p sealantern-feature
    cargo test -p sealantern-infra --all-features
    cargo test -p sealantern-contract
    cargo test -p sealantern-i18n
    cargo test -p sealantern-server
    cargo test --bin sealantern -p sealantern
}

case "${1:-}" in
    frontend-lint) check_frontend ;;
    frontend)
        check_frontend
        pnpm test
        ;;
    test) test_backend ;;
    backend)
        cargo fmt --all -- --check
        cargo check --workspace --all-targets
        cargo clippy --workspace --all-targets -- -D warnings
        test_backend
        ;;
    *)
        echo "usage: check.sh <frontend|frontend-lint|backend|test>" >&2
        exit 2
        ;;
esac
