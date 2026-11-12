#!/bin/bash
# 把 release 产物打成 dist/：hippo.app（GUI）+ ov + hippo-server + zip。
# 用法：先 `CARGO_TARGET_DIR=$PWD/target-release cargo build --release --workspace`，再 `scripts/package.sh`
set -euo pipefail
cd "$(dirname "$0")/.."
T=target-release/release
VER=$(grep -m1 '^version' Cargo.toml | sed 's/.*"\(.*\)"/\1/')
for b in hippo hippo hippo-server; do [ -x "$T/$b" ] || { echo "缺少 $T/$b，请先 release 构建"; exit 1; }; done

rm -rf dist && mkdir -p dist/hippo.app/Contents/{MacOS,Resources} dist/bin
cp "$T/hippo" dist/hippo.app/Contents/MacOS/hippo
cp "$T/ov" "$T/hippo-server" dist/bin/

cat > dist/hippo.app/Contents/Info.plist <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
  <key>CFBundleName</key><string>hippo</string>
  <key>CFBundleDisplayName</key><string>hippo</string>
  <key>CFBundleIdentifier</key><string>com.usight.hippo</string>
  <key>CFBundleVersion</key><string>$VER</string>
  <key>CFBundleShortVersionString</key><string>$VER</string>
  <key>CFBundleExecutable</key><string>hippo</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>LSMinimumSystemVersion</key><string>11.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
</dict></plist>
PLIST

# 本机用的临时签名（ad-hoc）。分发给别人需要开发者证书签名 + 公证，见 README。
codesign --force --deep --sign - dist/hippo.app
cat > dist/README.txt <<TXT
hippo $VER
- hippo.app            桌面客户端（双击打开；首次若被拦截：右键 → 打开）
- bin/ov                  命令行
- bin/hippo-server   HTTP 服务（先运行 hippo-server init）
数据与配置目录：~/.hippo/（环境变量 HIPPO_HOME 可改）
TXT
(cd dist && zip -qr "hippo-$VER-macos-x86_64.zip" hippo.app bin README.txt)
echo "完成："; ls -lh dist
