#!/usr/bin/env bash
# 构建 Windows（x64 MSVC）桌面版 LAN Voice，产物输出到 dist/windows/
# 对应手册第二章「公共准备：工具链与 core crate」与第六章「Windows（PC）构建」。
set -euo pipefail
cd "$(dirname "$0")/.."

# libopus 的构建脚本（opusic-sys）需要 cmake。优先用 PATH 里已有的 cmake；
# 否则从 Visual Studio 自带的 CMake 目录里找（装了「使用 C++ 的桌面开发」工作负载就有）。
if ! command -v cmake >/dev/null 2>&1; then
  VSWHERE="/c/Program Files (x86)/Microsoft Visual Studio/Installer/vswhere.exe"
  if [ -x "$VSWHERE" ]; then
    VS_PATH="$("$VSWHERE" -latest -products '*' -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath 2>/dev/null | tr -d '\r' || true)"
    if [ -n "$VS_PATH" ]; then
      VS_UNIX="$(cygpath -u "$VS_PATH" 2>/dev/null || echo "$VS_PATH")"
      CANDIDATE="$VS_UNIX/Common7/IDE/CommonExtensions/Microsoft/CMake/CMake/bin"
      if [ -d "$CANDIDATE" ]; then
        export PATH="$CANDIDATE:$PATH"
      fi
    fi
  fi
fi
if ! command -v cmake >/dev/null 2>&1; then
  echo "错误：未找到 cmake。请安装 Visual Studio Build Tools 的「使用 C++ 的桌面开发」工作负载（包含 MSVC、Windows SDK 与 CMake）。" >&2
  exit 1
fi

echo "==> [1/3] 运行 core 纯逻辑测试与本机回环测试"
cargo test -p callcore

echo "==> [2/3] 编译 core（x86_64-pc-windows-msvc，产出 rlib / staticlib / cdylib）"
cargo build --release -p callcore --target x86_64-pc-windows-msvc

echo "==> [3/3] 编译桌面壳（Slint + cpal）"
cargo build --release -p desktop

DIST="dist/windows"
mkdir -p "$DIST"
cp target/release/lanvoice.exe "$DIST/lanvoice.exe"
cp README.md "$DIST/README.md"
echo
echo "构建完成：$DIST/lanvoice.exe"
echo "同机双实例自测：先运行 $DIST/lanvoice.exe，再运行 $DIST/lanvoice.exe --port 9001 --name 测试B，然后呼叫 127.0.0.1:9001"
