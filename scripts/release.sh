#!/usr/bin/env bash
# Build, sign and publish a release. The version comes from the workspace Cargo.toml.
#   ./scripts/release.sh             # prepare everything in dist/release, publish nothing
#   ./scripts/release.sh --publish   # also create the GitHub release (asks first)
# Signing happens here, on the maintainer's computer; the key never goes to GitHub.
set -euo pipefail

ROOT_DIR="$(cd "$(dirname "$0")/.." && pwd)"
REPO="lcy0828/evuios"
PACKAGE="evuios-linux-amd64.tar.gz"
OUT="$ROOT_DIR/dist/release"
KEY_DIR="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/release"
KEY="$KEY_DIR/id_ed25519"
PUBLISH=0
[ "${1:-}" != "--publish" ] || PUBLISH=1

die() { echo "错误：$*" >&2; exit 1; }
cd "$ROOT_DIR"

VERSION="v$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)"
[ -z "$(git status --porcelain)" ] || die "工作区有未提交的改动，发布内容必须和仓库里的代码一致"
if [ "$PUBLISH" = 1 ]; then
    git fetch -q origin main
    [ "$(git rev-parse HEAD)" = "$(git rev-parse origin/main)" ] || die "本地代码和 origin/main 不一致，请先推送"
    ! gh release view "$VERSION" -R "$REPO" >/dev/null 2>&1 || die "$VERSION 已经发布过，请先修改 Cargo.toml 里的版本号"
fi

# EVUI 投屏 is a part of EvuiOS, but built in its own project.
[ ! -f scripts/local.env ] || . scripts/local.env
[ -f "${EVUIOS_CONNECT_DIR:-}/evpkg.json" ] || die "正式版要带上 EVUI 投屏，请在 scripts/local.env 里用 EVUIOS_CONNECT_DIR 写明它打包好的目录"

if [ ! -f "$KEY" ]; then
    (umask 077 && mkdir -p "$KEY_DIR")
    ssh-keygen -q -t ed25519 -N "" -C evuios-release -f "$KEY"
    echo "已生成发布签名密钥：${KEY_DIR}，请立即备份" >&2
fi

# This release distributes OTA and the vehicle table. The app index is signed separately.
STORE_PUB="${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/store/publisher.pub"
[ -f "$STORE_PUB" ] || die "缺少商店公钥，首次发布请按照 evuios-store 发布说明准备独立的商店密钥"
export EVUIOS_OFFICIAL_SOURCE="https://dl.evui.cn/system/repo.json"
EVUIOS_SKIP_TESTS=0 "$ROOT_DIR/scripts/build_linux_amd64.sh"

rm -rf "$OUT"
mkdir -p "$OUT/.check"
cp "dist/$PACKAGE" "$OUT/"
tar -xzf "$OUT/$PACKAGE" -C "$OUT/.check"
for p in "$OUT"/.check/evuios/local-repos/*.evpkg; do mkdir "$p.d" && tar -xzf "$p" -C "$p.d"; done
# PKCS#8 readers include the literal label PRIVATE KEY. Reject actual PEM delimiters,
# sensitive filenames and build paths, including contents inside bundled packages.
python3 "$ROOT_DIR/scripts/check_release.py" "$OUT/.check"
rm -rf "$OUT/.check"

PUBLIC_KEY="$(cut -d' ' -f1,2 "$KEY.pub")"
sed "s|^RELEASE_KEY=\"\"\$|RELEASE_KEY=\"$PUBLIC_KEY\"|" scripts/evuios.sh >"$OUT/evuios.sh"
grep -qF "$PUBLIC_KEY" "$OUT/evuios.sh" || die "没能把发布公钥写入 evuios.sh"
chmod 755 "$OUT/evuios.sh"
(
    cd "$OUT"
    if command -v sha256sum >/dev/null 2>&1; then sha256sum "$PACKAGE" evuios.sh; else shasum -a 256 "$PACKAGE" evuios.sh; fi >SHA256SUMS
    ssh-keygen -q -Y sign -f "$KEY" -n evuios-release SHA256SUMS
)

FIRMWARE="$(sed -n 's/^PLUGIN_FIRMWARE="\(.*\)"$/\1/p' scripts/evuios.sh)"
"$ROOT_DIR/target/release/evpkg" repo "$OUT" --key "${EVUIOS_SIGNING_KEY_DIR:-$HOME/.config/evuios/keys}/official/publisher.secret" \
    --id evui.online --name "EvuiOS 系统更新" --base-url "https://dl.evui.cn/system/releases/$VERSION" \
    --platform "$OUT/$PACKAGE" --platform-version "$VERSION" --firmware "$(echo "$FIRMWARE" | tr ' ' ,)" --car-table qtcar-bridge/car_table.json --notes "${EVUIOS_RELEASE_NOTES:-}"

cat >"$OUT/notes.md" <<EOF
> 早期测试版本。需要 AMD Ryzen 车机，并且你已经能用 root 通过 SSH 登录自己的车机。使用前请阅读 [README](https://github.com/$REPO#readme)。

**安装**（在电脑上运行，支持 macOS、Linux 和 WSL）

\`\`\`bash
curl -fLO https://dl.evui.cn/system/releases/$VERSION/evuios.sh
bash evuios.sh install --host <车机地址> --port <SSH 端口>
\`\`\`

安装脚本会校验签名、检查车机，启动失败时自动恢复原来的版本。详细步骤和卸载方法见[安装说明](https://github.com/$REPO/blob/$VERSION/docs/INSTALL.md)。
EOF

echo "已准备好 ${VERSION}："
ls -lh "$OUT"
if [ "$PUBLISH" = 0 ]; then
    echo "还没有发布。用商店仓库的 publish.py 发布到 dl.evui.cn，--publish 仅用于另发 GitHub 镜像。"
    exit 0
fi
printf '将公开发布 %s 到 github.com/%s，继续？[y/N] ' "$VERSION" "$REPO"
read -r answer
[ "$answer" = y ] || die "已取消"
gh release create "$VERSION" -R "$REPO" --target "$(git rev-parse HEAD)" --title "EvuiOS $VERSION" \
    --notes-file "$OUT/notes.md" "$OUT/$PACKAGE" "$OUT/evuios.sh" "$OUT/SHA256SUMS" "$OUT/SHA256SUMS.sig" \
    "$OUT/repo.json" "$OUT/repo.json.sig.json"
