#!/usr/bin/env bash
# Copies the shared libraries a self-contained .NET publish loads from the system into the publish folder, so the
# folder can become a dotnet-self-contained artifact (JAM-727 decisions 112, 113, 115, 116 and 118). An instance's root is
# its artifact and nothing else, so the C runtime, the C++ runtime and ICU must be files in the artifact.
#
# Usage: dotnet-runtime-libs.sh <publish folder>
#
# The libraries come from four pinned Ubuntu 24.04 packages, each checked against its SHA-256 before it is unpacked
# (docs/allowed-dependencies.md, Platform). Only the libraries are copied, as regular files at their usual paths
# (artifact format 1 holds no links), with each package's copyright notice at usr/share/doc/<package>/copyright
# (decision 118). GCC's runtime libraries carry their notice in a fifth package, gcc-14-base, from which only the
# notice is taken. Build tooling: this script never ships. Needs curl, sha256sum and dpkg-deb.
set -euo pipefail

if [ "$#" -ne 1 ] || [ ! -d "$1" ]; then
    echo "usage: $0 <publish folder>" >&2
    exit 2
fi
out=$(cd "$1" && pwd)

mirror=http://archive.ubuntu.com/ubuntu
# path in the archive, SHA-256
packages=(
    "pool/main/g/glibc/libc6_2.39-0ubuntu8.13_amd64.deb e6fe66bfd5bbb40043020611458689937464965f928832128bb952deb6c4e37f"
    "pool/main/g/gcc-14/libgcc-s1_14.2.0-4ubuntu2~24.04.1_amd64.deb aa7fadbe33b78bcf99885318040601c550c208929565b179891d9a3cc2aa68cd"
    "pool/main/g/gcc-14/libstdc++6_14.2.0-4ubuntu2~24.04.1_amd64.deb a51f8de7829211db961a31f02158058ad1a95f92ac6d0a5dff6350e2821c54c0"
    "pool/main/i/icu/libicu74_74.2-1ubuntu3.3_amd64.deb 8f7ffb2b03dbad52edd6244b80ea17a08c6ac72852a0755c799cfa0ad29548d0"
    "pool/main/g/gcc-14/gcc-14-base_14.2.0-4ubuntu2~24.04.1_amd64.deb b95c172411a7fdae70307cf33a9f5320ba5e056b556454543dd5b679d5ce1c4f"
)

# The notices: libgcc-s1's and libstdc++6's doc folders are links to gcc-14-base's.
notices=(libc6 gcc-14-base libicu74)

# The libraries, relative to usr/lib/x86_64-linux-gnu in the packages and in the publish folder.
libs=(
    libc.so.6 libm.so.6 libdl.so.2 libpthread.so.0 librt.so.1
    libgcc_s.so.1 libstdc++.so.6
    libicuuc.so.74 libicui18n.so.74 libicudata.so.74
)

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

for p in "${packages[@]}"; do
    path=${p% *}
    sum=${p#* }
    deb="$work/${path##*/}"
    curl --fail --silent --show-error --location --retry 4 --output "$deb" "$mirror/$path"
    echo "$sum  $deb" | sha256sum --check --quiet
    dpkg-deb --extract "$deb" "$work/root"
done

lib=usr/lib/x86_64-linux-gnu
mkdir -p "$out/$lib" "$out/lib64"
for l in "${libs[@]}"; do
    # -L follows the package's symlinks, so each library lands as a regular file.
    cp -L "$work/root/$lib/$l" "$out/$lib/$l"
done
# The program interpreter the apphost names (PT_INTERP), at the path the kernel opens.
cp -L "$work/root/$lib/ld-linux-x86-64.so.2" "$out/lib64/ld-linux-x86-64.so.2"
chmod 0755 "$out/lib64/ld-linux-x86-64.so.2"
for n in "${notices[@]}"; do
    mkdir -p "$out/usr/share/doc/$n"
    cp -L "$work/root/usr/share/doc/$n/copyright" "$out/usr/share/doc/$n/copyright"
done
echo "copied ${#libs[@]} libraries, the program interpreter and ${#notices[@]} copyright notices into $out"
