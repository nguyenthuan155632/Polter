#!/bin/sh
# Builds Polter.exe for Windows (x86_64) with its icon, version information and manifest, and a
# zip with a SHA-256 file next to it. Runs inside the Windows build container:
#
#   packaging/windows/dev.sh packaging/windows/build.sh [options]
#
# Options:
#   --manifest-path PATH   crate to build (default crates/app/Cargo.toml)
#   --bin NAME             binary target (default: the crate's only binary)
#   --example NAME         build an example instead of a binary
#   --version X.Y.Z        version to stamp (default: the crate's version)
#   --windowed             windowed program, no console (default: a console program; the host
#                          prints its link and QR code there and hides it with --background)
#   --out DIR              output folder (default packaging/build/windows)
#
# There is no installer and no code signing yet: Windows SmartScreen warns on the first start.
set -eu

root=$(cd "$(dirname "$0")/../.." && pwd)
manifest="$root/crates/app/Cargo.toml"
target_kind=""
target_name=""
version=""
subsystem=console
out="$root/packaging/build/windows"
while [ $# -gt 0 ]; do
  case "$1" in
    --manifest-path) manifest=$(cd "$(dirname "$2")" && pwd)/$(basename "$2"); shift 2 ;;
    --bin) target_kind=--bin; target_name=$2; shift 2 ;;
    --example) target_kind=--example; target_name=$2; shift 2 ;;
    --version) version=$2; shift 2 ;;
    --windowed) subsystem=windows; shift ;;
    --out) out=$2; shift 2 ;;
    *) echo "unknown option: $1" >&2; exit 2 ;;
  esac
done

triple=x86_64-pc-windows-gnu
if [ -z "$version" ]; then
  version=$(sed -n '/^\[package\]/,/^\[/s/^version *= *"\([^"]*\)".*/\1/p' "$manifest" | head -n 1)
fi
case "$version" in
  *[!0-9.]* | "") echo "version must be numbers and dots, got '$version'" >&2; exit 2 ;;
esac
# Windows wants four numbers: 1.2.3 becomes 1,2,3,0.
set -- $(echo "$version" | tr '.' ' ') 0 0 0 0
v1=$1 v2=$2 v3=$3 v4=$4
app=Polter
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
mkdir -p "$out"

echo "== icon"
icon_src="$root/web/assets/polter-icon-512.png"
for s in 16 20 24 32 40 48 64 128 256; do
  ffmpeg -v error -y -i "$icon_src" -vf "scale=$s:$s:flags=lanczos" "$work/icon-$s.png"
done
python3 "$root/packaging/windows/make_ico.py" "$work/app.ico" "$work"/icon-*.png

echo "== resources"
sed -e "s/@VERSION@/$v1.$v2.$v3.$v4/g" "$root/packaging/windows/Polter.manifest" > "$work/app.manifest"
year=$(date -u +%Y)
cat > "$work/app.rc" <<EOF
#include <winver.h>
1 ICON "app.ico"
1 24 "app.manifest"
VS_VERSION_INFO VERSIONINFO
FILEVERSION $v1,$v2,$v3,$v4
PRODUCTVERSION $v1,$v2,$v3,$v4
FILEFLAGSMASK 0x3fL
FILEFLAGS 0x0L
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
FILESUBTYPE 0x0L
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904b0"
    BEGIN
      VALUE "CompanyName", "$app"
      VALUE "FileDescription", "$app remote desktop host"
      VALUE "FileVersion", "$version"
      VALUE "InternalName", "$app"
      VALUE "LegalCopyright", "Copyright $year $app contributors. AGPL-3.0-only."
      VALUE "OriginalFilename", "$app.exe"
      VALUE "ProductName", "$app"
      VALUE "ProductVersion", "$version"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
EOF
(cd "$work" && x86_64-w64-mingw32-windres --input-format=rc --output-format=coff -o app.res.o app.rc)

echo "== build"
target_dir=${CARGO_TARGET_DIR:-$root/target}
# Static C runtime pieces (no libgcc or winpthread DLLs next to the program).
export CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUSTFLAGS="-C target-feature=+crt-static"
cargo rustc --release --target "$triple" --manifest-path "$manifest" $target_kind $target_name -- \
  -C link-arg="$work/app.res.o" -C link-arg=-Wl,--subsystem,$subsystem:10.0
if [ "$target_kind" = --example ]; then
  built="$target_dir/$triple/release/examples/$target_name.exe"
else
  name=${target_name:-$(sed -n '/^\[package\]/,/^\[/s/^name *= *"\([^"]*\)".*/\1/p' "$manifest" | head -n 1)}
  built="$target_dir/$triple/release/$name.exe"
  [ -f "$built" ] || built=$(ls -t "$target_dir/$triple/release/"*.exe | head -n 1)
fi
cp "$built" "$out/$app.exe"
x86_64-w64-mingw32-strip "$out/$app.exe"

echo "== checks"
dlls=$(x86_64-w64-mingw32-objdump -p "$out/$app.exe" | sed -n 's/^\tDLL Name: //p' | tr 'A-Z' 'a-z' | sort -u)
echo "imports:" $dlls
for d in $dlls; do
  case "$d" in
    api-ms-win-*|advapi32.dll|bcrypt.dll|bcryptprimitives.dll|combase.dll|comctl32.dll|crypt32.dll|d3d11.dll|dwmapi.dll|dxgi.dll|gdi32.dll|imm32.dll|iphlpapi.dll|kernel32.dll|msvcrt.dll|ntdll.dll|ole32.dll|oleaut32.dll|secur32.dll|setupapi.dll|shcore.dll|shell32.dll|shlwapi.dll|user32.dll|userenv.dll|uxtheme.dll|version.dll|winmm.dll|ws2_32.dll|mfplat.dll|mfreadwrite.dll|mf.dll|avrt.dll|dbghelp.dll|ucrtbase.dll) ;;
    *) echo "unexpected DLL dependency: $d (the program must run without extra DLLs)" >&2; exit 1 ;;
  esac
done
x86_64-w64-mingw32-objdump -h "$out/$app.exe" | grep -q '\.rsrc' || { echo "no resources in $app.exe" >&2; exit 1; }
grep -q 'PerMonitorV2' "$out/$app.exe" || { echo "manifest missing" >&2; exit 1; }

echo "== package"
cp "$root/packaging/windows/README.txt" "$work/README.txt"
zip_name="$app-$version-windows-x86_64.zip"
python3 - "$out/$zip_name" "$out/$app.exe" "$work/README.txt" "$root/LICENSE" <<'EOF'
import os, sys, zipfile
dest, *files = sys.argv[1:]
with zipfile.ZipFile(dest, "w", zipfile.ZIP_DEFLATED, compresslevel=9) as z:
    for f in files:
        if os.path.isfile(f):
            z.write(f, os.path.basename(f) + ("" if os.path.basename(f) != "LICENSE" else ".txt"))
EOF
(cd "$out" && sha256sum "$zip_name" > "$zip_name.sha256" && sha256sum "$app.exe" > "$app.exe.sha256")
ls -l "$out"
cat "$out/$zip_name.sha256"
