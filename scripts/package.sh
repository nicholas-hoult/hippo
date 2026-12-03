#!/bin/bash
# 把 release 产物打成 dist/：Hippo.app（GUI）+ hippo + hippo-server + zip。
# 用法：先 `CARGO_TARGET_DIR=$PWD/target-release cargo build --release --workspace`，再 `scripts/package.sh`
#
# 签名与公证（都走环境变量，密钥和证书名不进仓库；不设就是 ad-hoc 签名，只能本机用）：
#   HIPPO_SIGN_IDENTITY   Developer ID Application 证书名或 SHA-1（`security find-identity -v -p codesigning` 查）
#   公证二选一：
#     HIPPO_NOTARY_PROFILE                          先用 `xcrun notarytool store-credentials` 存好的钥匙串配置名
#     HIPPO_NOTARY_KEY / _KEY_ID / _ISSUER          App Store Connect API 密钥（.p8 路径、Key ID、Issuer ID）
set -euo pipefail
cd "$(dirname "$0")/.."
T=target-release/release
VER=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)"/\1/')
for b in hippo-app hippo hippo-server; do [ -x "$T/$b" ] || { echo "缺少 $T/${b}，请先 release 构建"; exit 1; }; done

rm -rf dist && mkdir -p dist/Hippo.app/Contents/{MacOS,Resources} dist/bin
cp "$T/hippo-app" dist/Hippo.app/Contents/MacOS/hippo-app
cp "$T/hippo" "$T/hippo-server" dist/bin/
cp assets/Hippo.icns dist/Hippo.app/Contents/Resources/Hippo.icns

cat > dist/Hippo.app/Contents/Info.plist <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>Hippo</string>
  <key>CFBundleDisplayName</key><string>Hippo</string>
  <key>CFBundleIdentifier</key><string>com.usight.hippo</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>CFBundleExecutable</key><string>hippo-app</string>
  <key>CFBundleIconFile</key><string>Hippo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict></plist>
PLIST

if [ -n "${HIPPO_SIGN_IDENTITY:-}" ]; then
  # Developer ID 签名：hardened runtime + 安全时间戳，公证的硬性要求。先签命令行，再签 app
  for f in dist/bin/hippo dist/bin/hippo-server; do
    codesign --force --options runtime --timestamp --sign "$HIPPO_SIGN_IDENTITY" "$f"
  done
  codesign --force --options runtime --timestamp --sign "$HIPPO_SIGN_IDENTITY" dist/Hippo.app
  codesign --verify --strict --verbose=2 dist/Hippo.app
else
  # 本机用的临时签名（ad-hoc）。分发给别人需要开发者证书签名 + 公证（见上面的环境变量）。
  codesign --force --deep --sign - dist/Hippo.app
fi
cat > dist/README.txt <<TXT
Hippo $VER
- Hippo.app            桌面客户端（双击打开；首次若被拦截：右键 → 打开）
- bin/hippo             命令行
- bin/hippo-server      HTTP 服务（先运行 hippo-server init）
数据与配置目录：~/.hippo/（环境变量 HIPPO_HOME 可改）
TXT
ZIP="hippo-$VER-macos-x86_64.zip"
make_zip() { rm -f "dist/$ZIP"; (cd dist && zip -qry "$ZIP" Hippo.app bin README.txt); }
make_zip

if [ -n "${HIPPO_SIGN_IDENTITY:-}" ] && { [ -n "${HIPPO_NOTARY_PROFILE:-}" ] || [ -n "${HIPPO_NOTARY_KEY:-}" ]; }; then
  if [ -n "${HIPPO_NOTARY_PROFILE:-}" ]; then
    AUTH=(--keychain-profile "$HIPPO_NOTARY_PROFILE")
  else
    AUTH=(--key "$HIPPO_NOTARY_KEY" --key-id "$HIPPO_NOTARY_KEY_ID" --issuer "$HIPPO_NOTARY_ISSUER")
  fi
  echo "提交公证（通常几分钟）…"
  xcrun notarytool submit "dist/$ZIP" "${AUTH[@]}" --wait | tee dist/notary.log
  grep -q "status: Accepted" dist/notary.log || { echo "公证未通过，详情: xcrun notarytool log <id>"; exit 1; }
  xcrun stapler staple dist/Hippo.app    # 把票据装订进 app，离线也能通过 Gatekeeper
  make_zip                                # 重新打包，zip 里的 app 带票据
  rm -f dist/notary.log
  spctl --assess --type execute -v dist/Hippo.app
fi
echo "完成："; ls -lh dist
