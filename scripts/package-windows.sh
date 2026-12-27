#!/usr/bin/env bash
# 把 dist/windows 下的产物 + README + 截图打包成 dist/LANVoice-0.1.0-win64.zip
# 依赖：已执行 scripts/build-windows.sh；打包步骤需要 python（有 zipfile 即可）。
set -euo pipefail
cd "$(dirname "$0")/.."
bash scripts/build-windows.sh
python - <<'PY'
import pathlib
import zipfile

root = pathlib.Path(".")
out = root / "dist" / "LANVoice-0.1.0-win64.zip"
with zipfile.ZipFile(out, "w", zipfile.ZIP_DEFLATED) as z:
    z.write(root / "dist/windows/lanvoice.exe", "LANVoice/lanvoice.exe")
    z.write(root / "README.md", "LANVoice/README.md")
    docs = root / "docs" / "screenshots"
    if docs.exists():
        for p in sorted(docs.glob("*.png")):
            z.write(p, f"LANVoice/docs/screenshots/{p.name}")
    brand = root / "brand"
    for name in ("lanvoice.ico", "lanvoice-icon-256.png", "lanvoice-logo-horizontal-tagline.png", "lanvoice-banner.png", "lanvoice-brand-sheet.png"):
        p = brand / name
        if p.exists():
            z.write(p, f"LANVoice/brand/{name}")
print(f"打包完成: {out} ({out.stat().st_size / 1024 / 1024:.1f} MB)")
PY
