"""Package Sheen Studio into lite and full release zips.

The version comes from the single source of truth: the `[workspace.package]`
version in `Cargo.toml`. Bump it there and re-run; never hard-code a version
here. If the release binaries are missing the script fails before writing
anything, so it can never ship an empty or partial package.
"""
import os
import re
import sys
import zipfile

ROOT = os.getcwd()
OUT = os.path.join(ROOT, "dist-packages")


def workspace_version(cargo_toml=os.path.join(ROOT, "Cargo.toml")):
    """Read the version under `[workspace.package]` from Cargo.toml."""
    with open(cargo_toml, encoding="utf-8") as handle:
        text = handle.read()
    section = re.search(r"\[workspace\.package\](.*?)(?:\n\[|\Z)", text, re.S)
    if not section:
        sys.exit("cannot find [workspace.package] in Cargo.toml")
    match = re.search(r'^\s*version\s*=\s*"([^"]+)"', section.group(1), re.M)
    if not match:
        sys.exit("cannot find version under [workspace.package] in Cargo.toml")
    return match.group(1)


VERSION = workspace_version()

binaries = ["target/release/sheen-studio.exe", "target/release/sheen.exe"]

# Fail fast, with the fix, before creating anything.
missing = [path for path in binaries if not os.path.isfile(os.path.join(ROOT, path))]
if missing:
    sys.exit(
        "missing release binaries: "
        + ", ".join(missing)
        + "\nrun `cargo build --release` first"
    )

os.makedirs(OUT, exist_ok=True)

lite_zip = os.path.join(OUT, f"sheen-studio-lite-{VERSION}.zip")
full_zip = os.path.join(OUT, f"sheen-studio-full-{VERSION}.zip")

lite_readme = f"""Sheen Studio {VERSION}
=================================

双击 sheen-studio.exe 即可打开工作室，不需要安装 Rust / Node / 命令行。

目录内容
  sheen-studio.exe  工作室（Tauri 2 + WebView2）
  sheen.exe         特效渲染后端，必须与 sheen-studio.exe 同目录

系统要求
  - Windows 10 / 11
  - Microsoft Edge WebView2 Runtime（系统通常自带）

使用
  1. 双击 sheen-studio.exe
  2. 左侧选效果，中间调参数，右侧点“预览”看画面
  3. “运行 2s”会在桌面额外创建一个全屏叠加窗口，2 秒后自动结束
  4. 自然语言生成：先在“设置”页填 Base URL / Model / API Key 并保存

数据位置
  配置：%APPDATA%\\Sheen Studio\\config.json
  凭据：Windows 凭据管理器 target = sheen-studio/llm-api-key
"""

with zipfile.ZipFile(lite_zip, "w", zipfile.ZIP_DEFLATED) as archive:
    for path in binaries:
        archive.write(path, os.path.basename(path))
    archive.writestr("README.txt", lite_readme)

skip_dirs = {
    "target",
    "out",
    ".git",
    "node_modules",
    "gen",
    ".trae",
    ".codeartsdoer",
    ".workbuddy",
    ".security",
    ".vscode",
    ".idea",
    "dist-packages",
}
skip_suffixes = (".pdb", ".log", ".zip")

with zipfile.ZipFile(full_zip, "w", zipfile.ZIP_DEFLATED) as archive:
    for base, dirs, files in os.walk(ROOT):
        dirs[:] = [d for d in dirs if d not in skip_dirs]
        rel = os.path.relpath(base, ROOT)
        for name in files:
            if name.startswith("_") or name.endswith(skip_suffixes):
                continue
            path = os.path.join(base, name)
            rel_path = name if rel == "." else os.path.join(rel, name)
            archive.write(path, f"sheen-{VERSION}/{rel_path.replace(os.sep, '/')}")
    for path in binaries:
        archive.write(path, f"sheen-{VERSION}/bin/{os.path.basename(path)}")

print("lite", lite_zip, os.path.getsize(lite_zip))
print("full", full_zip, os.path.getsize(full_zip))