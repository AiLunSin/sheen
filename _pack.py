import os
import zipfile

ROOT = os.getcwd()
OUT = os.path.join(ROOT, "dist-packages")
os.makedirs(OUT, exist_ok=True)
VERSION = "0.1.3"

lite_zip = os.path.join(OUT, f"sheen-studio-lite-{VERSION}.zip")
full_zip = os.path.join(OUT, f"sheen-studio-full-{VERSION}.zip")

lite_readme = """Sheen Studio 0.1.3
==================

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

binaries = ["target/release/sheen-studio.exe", "target/release/sheen.exe"]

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