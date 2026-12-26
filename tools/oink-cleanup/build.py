"""Build the standalone x64 Windows cleanup executable with the MSVC SDK."""
import os
import json
from pathlib import Path
import shutil
import re
import subprocess
import sys
import uuid

source = Path(__file__).resolve().parent
out = Path(sys.argv[1]).resolve()
subprocess.run([sys.executable, str(source / "test_inventory.py")], check=True)
out.mkdir(parents=True, exist_ok=True)
# Match packaging/windows/build.py. A hard crash or broken MSI can leave
# only a packed component client code, with no Product or UpgradeCode key.
identity = json.loads((source.parents[1] / "packaging" / "identity.json").read_text(encoding="utf-8"))
namespace = uuid.UUID(identity["windows"]["upgrade_code"])
codes = "\n".join(f'    L"{{{str(uuid.uuid5(namespace, str(build))).upper()}}}",'
                  for build in range(308000, 309000))
(out / "msi-product-codes.inc").write_text(
    "constexpr const wchar_t* w38ProductCodes[] = {\n" + codes + "\n};\n", encoding="ascii",
)
if not shutil.which("cl.exe"):
    vswhere = Path(os.environ["ProgramFiles(x86)"]) / "Microsoft Visual Studio/Installer/vswhere.exe"
    vs = subprocess.check_output(
        [vswhere, "-latest", "-products", "*", "-requires",
         "Microsoft.VisualStudio.Component.VC.Tools.x86.x64", "-property", "installationPath", "-utf8"],
        encoding="utf-8",
    ).strip()
    if not vs:
        raise SystemExit("Visual Studio C++ build tools are required")
    vcvars = Path(vs) / "VC/Auxiliary/Build/vcvars64.bat"
    result = subprocess.check_output(f'cmd.exe /d /s /c ""{vcvars}" >nul && set"', encoding="utf-8", errors="replace")
    os.environ.update(line.split("=", 1) for line in result.splitlines() if "=" in line and not line.startswith("="))

# Embed the existing MSI boot runner only for verified Cloud Files debt.
# The standalone download still consists of a single executable.
resume = source.parents[1] / "packaging" / "windows" / "UninstallResume.cpp"
subprocess.run(
    ["cl.exe", "/nologo", "/MT", "/std:c++17", "/EHsc", "/W4", "/WX", "/DUNICODE", "/D_UNICODE",
     str(resume), "/Fo:UninstallResume.obj", "/Fe:UninstallResume.exe",
     "advapi32.lib", "shell32.lib", "ole32.lib", "uuid.lib"],
    cwd=out, check=True,
)
(out / "UninstallResume.rc").write_text('381 RCDATA "UninstallResume.exe"\n', encoding="ascii")
subprocess.run(["rc.exe", "/nologo", "/foUninstallResume.res", "UninstallResume.rc"], cwd=out, check=True)
subprocess.run(
    ["cl.exe", "/nologo", "/MT", "/std:c++17", "/EHsc", "/W4", "/WX", "/O2", "/utf-8", "/Z7",
     "/I", str(out),
     "/DUNICODE", "/D_UNICODE", "/DWIN32_LEAN_AND_MEAN", "/DNOMINMAX", "/D_WIN32_WINNT=0x0A00",
     "/DNTDDI_VERSION=0x0A000006",
     *sorted(map(str, source.glob("*.cpp"))), "UninstallResume.res", "/Fe:OinkCleanup.exe", "/link",
     "/SUBSYSTEM:WINDOWS", "/MACHINE:X64", "/MANIFEST:EMBED", "/DEPENDENTLOADFLAG:0x800",
     "/DEBUG:FULL", "/PDB:OinkCleanup.pdb", "/PDBALTPATH:%_PDB%", "/OPT:REF", "/OPT:ICF",
     "/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' "
     "version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'",
     "/MANIFESTUAC:level='requireAdministrator' uiAccess='false'",
     "advapi32.lib", "ole32.lib", "oleaut32.lib", "shell32.lib", "user32.lib",
     "gdi32.lib", "comctl32.lib", "taskschd.lib", "msi.lib", "setupapi.lib", "newdev.lib",
     "uuid.lib", "bcrypt.lib", "rstrtmgr.lib", "xmllite.lib"],
    cwd=out, check=True,
)

imports = subprocess.check_output(
    ["dumpbin.exe", "/nologo", "/dependents", "OinkCleanup.exe"], cwd=out, encoding="utf-8", errors="replace",
)
dependencies = re.findall(r"^\s*([A-Za-z0-9_.-]+\.dll)\s*$", imports, re.MULTILINE | re.IGNORECASE)
forbidden = r"vcruntime|msvcp|msvcr|concrt|ucrtbase|api-ms-win-crt|webview2"
if not dependencies or any(re.match(forbidden, name, re.IGNORECASE) for name in dependencies):
    raise RuntimeError("Unexpected dynamic runtime dependency in OinkCleanup.exe")
(out / "dependencies.txt").write_text(imports, encoding="utf-8")
(out / "load-config.txt").write_bytes(subprocess.check_output(
    ["dumpbin.exe", "/nologo", "/loadconfig", "OinkCleanup.exe"], cwd=out,
))
