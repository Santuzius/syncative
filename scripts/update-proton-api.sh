#!/usr/bin/env bash
# Bring everything that follows from the commit of the go-proton-api submodule (src/go/proton/api) in line with it: the commit and hash in nix/package.nix, Proton's versions of resty and go-crypto in src/go/go.mod (Go ignores a dependency's `replace` lines and would take upstream's go-crypto), and go.mod and go.sum themselves.
#
# Usage (from the repo root): move the submodule to the commit, then run scripts/update-proton-api.sh. vendorHash in nix/package.nix changes as well; see doc/packaging/release.md. The check workflow does both for Dependabot's pull requests.
set -euo pipefail

REPO="$(cd "$(dirname "$0")/.." && pwd)"
API="$REPO/src/go/proton/api"

if [ -z "${IN_NIX_SHELL:-}" ]; then
  exec nix-shell "$REPO/shell.nix" --run "$(printf '%q ' "$0" "$@")"
fi

rev="$(git -C "$API" rev-parse HEAD)"
hash="$(nix --extra-experimental-features 'nix-command flakes' flake prefetch --json "github:ProtonMail/go-proton-api/$rev" | jq -er .hash)"
sed -i "/protonApi = fetchFromGitHub {/,/};/{s#rev = \"[^\"]*\"#rev = \"$rev\"#;s#hash = \"[^\"]*\"#hash = \"$hash\"#}" "$REPO/nix/package.nix"

resty="$(cd "$API" && go list -m -f '{{.Replace.Path}}@{{.Replace.Version}}' github.com/go-resty/resty/v2)"
go_crypto="$(cd "$API" && go list -m -f '{{.Path}}@{{.Version}}' github.com/ProtonMail/go-crypto)"
cd "$REPO/src/go"
go mod edit -replace "github.com/go-resty/resty/v2=$resty" -replace "github.com/ProtonMail/go-crypto=$go_crypto"
go mod tidy
