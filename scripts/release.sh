#!/usr/bin/env bash
# release.sh - 打包软件并归档到 release/ 目录
# 用法: ./scripts/release.sh [version]
# 如果省略 version，从 tauri.conf.json 自动读取

set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "$0")" && pwd)"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"

cd "$PROJECT_DIR"

# 获取版本号
VERSION="${1:-$(python3 -c "import json; print(json.load(open('src-tauri/tauri.conf.json'))['version'])")}"

DMG_SRC="$PROJECT_DIR/src-tauri/target/release/bundle/dmg/Tuvis_${VERSION}_aarch64.dmg"
APP_SRC="$PROJECT_DIR/src-tauri/target/release/bundle/macos/Tuvis.app"
TAR_SRC="$PROJECT_DIR/src-tauri/target/release/bundle/macos/Tuvis.app.tar.gz"
HELPER_BIN="$APP_SRC/Contents/MacOS/tuvis-hook-listener"

# 顺序纪律（2026-12-06 复审 R9）：先出 app bundle 并校验 helper，再出 DMG。
# 不允许先出 DMG 后检查——那样失败时会留下可被误发的 DMG。
echo "🔨 Building app bundle v$VERSION..."
pnpm tauri build --bundles app --features hook-listener

# B2.2 发包阻断项：macOS 正式包必须随包分发 tuvis-hook-listener（Claude Hook
# 直启 helper，保留 AskUserQuestion 富载荷）。缺失即删掉可能存在的旧 DMG 并非零
# 退出——不许静默出包。
if [ ! -x "$HELPER_BIN" ]; then
  echo "❌ package blocked: $HELPER_BIN missing or not executable" >&2
  echo "   expected via src-tauri/tauri.conf.json bundle.externalBin + scripts/prepare-hook-helper.mjs" >&2
  rm -f "$DMG_SRC"
  exit 1
fi
echo "✅ hook helper bundled: Contents/MacOS/tuvis-hook-listener"

echo "🔨 Building DMG v$VERSION..."
pnpm tauri build --bundles dmg --features hook-listener

RELEASE_DIR="$PROJECT_DIR/release"
mkdir -p "$RELEASE_DIR"

echo "📦 Copying artifacts to $RELEASE_DIR/..."

if [ -f "$DMG_SRC" ]; then
  cp "$DMG_SRC" "$RELEASE_DIR/"
  echo "  ✅ DMG: Tuvis_${VERSION}_aarch64.dmg"
else
  echo "  ⚠️  DMG not found: $DMG_SRC"
fi

if [ -f "$TAR_SRC" ]; then
  cp "$TAR_SRC" "$RELEASE_DIR/"
  echo "  ✅ TAR: Tuvis.app.tar.gz"
else
  echo "  ⚠️  TAR not found: $TAR_SRC"
fi

# 生成 release notes 模板（如果不存在）
NOTES_DIR="$PROJECT_DIR/docs/release-notes"
mkdir -p "$NOTES_DIR"
NOTES_FILE="$NOTES_DIR/v${VERSION}.md"
if [ ! -f "$NOTES_FILE" ]; then
  cat > "$NOTES_FILE" << EOF
## v${VERSION} ($(date +%Y-%m-%d))

### 🚀 新增

### 🔧 优化

### 🐛 修复

### 📦 打包

- macOS DMG: \`Tuvis_${VERSION}_aarch64.dmg\`
- macOS .app: \`Tuvis.app\`
EOF
  echo "  📝 Created release notes template: $NOTES_FILE"
  echo "  ⚠️  请编辑 $NOTES_FILE 补充变更内容后提交"
fi

echo ""
echo "✅ Release v$VERSION ready in $RELEASE_DIR/"
ls -lh "$RELEASE_DIR/"
