#!/bin/bash
# Baut mdadm, smartctl, mkfs.xfs und mkfs.btrfs für amd64 und arm64: tools/werkzeuge.sh ZIELORDNER
# Braucht Zig (kommt mit cargo-zigbuild), curl und make.
set -euo pipefail
unset V # im Release-Ablauf die Version, in Makefiles aber etwas anderes
hier=$(realpath -m "${1:?Zielordner fehlt}")
rm -rf "$hier"
mkdir -p "$hier"/{quellen,bau,amd64,arm64}
cd "$hier"
hole() { # Datei, Prüfsumme, Adresse
  curl -fsSL --retry 5 --retry-all-errors -o "quellen/$1" "$3"
  echo "$2  quellen/$1" | sha256sum -c --quiet
}
K=https://www.kernel.org/pub/linux
laeufe=()
while read -r datei summe adresse; do
  hole "$datei" "$summe" "$adresse" & laeufe+=($!)
done <<EOF
mdadm-4.4.tar.xz 9b488f35ed153df99924b5fe41eed380e8512de8f18a118628cacdd681b1d573 $K/utils/raid/mdadm/mdadm-4.4.tar.xz
smartmontools-7.5.tar.gz 690b83ca331378da9ea0d9d61008c4b22dde391387b9bbad7f29387f2595f76e https://github.com/smartmontools/smartmontools/releases/download/RELEASE_7_5/smartmontools-7.5.tar.gz
xfsprogs-7.3.0.tar.xz 310c11e9e1d336064921cc123de5c84a331d5abe3c3b82aeadb89a191d34b449 $K/utils/fs/xfs/xfsprogs/xfsprogs-7.3.0.tar.xz
btrfs-progs-7.3.tar.xz d37b63403d25fe025704c758e6a3da0979ae50c30c5f02aa78e4410e7b346e3a $K/kernel/people/kdave/btrfs-progs/btrfs-progs-v7.3.tar.xz
util-linux-2.41.6.tar.xz e596083744e746be7d2823b62b43f4418dd7bf56303b4dc09e6fe8112fe3d7ed $K/utils/util-linux/v2.41/util-linux-2.41.6.tar.xz
inih-62.tar.gz 9c15fa751bb8093d042dae1b9f125eb45198c32c6704cd5481ccde460d4f8151 https://github.com/benhoyt/inih/archive/refs/tags/r62.tar.gz
userspace-rcu-0.15.7.tar.bz2 2556b83adc0f9b3ac8024e613e17d014d04c4c49110604ce55fcb14eae32edd3 https://lttng.org/files/urcu/userspace-rcu-0.15.7.tar.bz2
zlib-1.4.tar.xz 4f11c512053d7bab8d9e9b89bde3575add3e4c50a383b42ef6cb837035fc5a7c https://github.com/madler/zlib/releases/download/v1.4/zlib-1.4.tar.xz
EOF
for l in "${laeufe[@]}"; do wait "$l"; done

if command -v zig >/dev/null; then zig=(zig); else zig=(python3 -m ziglang); fi
baue() ( # Architektur, Ziel
  b=$hier/bau/$1 fest=$hier/bau/$1/fest
  mkdir -p "$b" "$fest"/{lib,include}
  for c in cc c++; do
    printf '#!/bin/sh\nexec %s %s -target %s "$@"\n' "${zig[*]}" $c "$2" > "$b/$c"
    chmod +x "$b/$c"
  done
  for q in quellen/*; do
    n=$(basename "$q") n=${n%-[0-9]*}
    mkdir "$b/$n"
    tar xf "$q" -C "$b/$n" --strip-components=1
  done
  # Bricht beim ersten Fehler ab und zeigt dann das Ende des Protokolls
  exec 3>&2 >"$b/log" 2>&1
  trap '[ $? = 0 ] || tail -30 "$b/log" >&3' EXIT
  make -C "$b/mdadm" -j2 mdadm CC="$b/cc" CWFLAGS=-w CHECK_RUN_DIR=0 LDFLAGS="-static -s" LDLIBS= \
    CXFLAGS="-O2 -DNO_LIBUDEV -D_LARGEFILE64_SOURCE -include libgen.h"
  cd "$b/smartmontools"
  ./configure --host="$2" --with-libcap-ng=no --with-libsystemd=no --without-gnupg \
    CC="$b/cc" CXX="$b/c++" CFLAGS=-O2 CXXFLAGS="-O2 -w" LDFLAGS="-static -s"
  make -j2 smartctl

  # Bibliotheken für die Dateisysteme
  export CC="$b/cc" CXX="$b/c++" CFLAGS="-O2 -w -I$fest/include" LDFLAGS="-L$fest/lib"
  export CXXFLAGS=$CFLAGS PKG_CONFIG=false
  cd "$b/util-linux"
  ./configure --host="$2" --prefix="$fest" --disable-shared --enable-static --disable-all-programs \
    --enable-libuuid --enable-libblkid --disable-nls --disable-bash-completion --without-python
  make -j2 install
  cd "$b/userspace-rcu"
  ./configure --host="$2" --prefix="$fest" --disable-shared --enable-static
  make -j2 -C include install
  make -j2 -C src install
  cd "$b/zlib"
  CHOST=$2 ./configure --prefix="$fest" --static
  make -j2 libz.a
  make install
  cd "$b/inih"
  "$b/cc" -O2 -c ini.c -o ini.o
  "${zig[@]}" ar rcs "$fest/lib/libinih.a" ini.o
  cp ini.h "$fest/include/"

  cd "$b/xfsprogs"
  ./configure --host="$2" --disable-shared --enable-static --enable-gettext=no --enable-scrub=no \
    --enable-libicu=no --with-systemd-unit-dir=no --with-crond-dir=no --with-udev-rule-dir=no
  make headers
  make -j2 mkfs LDFLAGS="$LDFLAGS -static -s"
  cd "$b/btrfs-progs"
  ./configure --host="$2" --disable-documentation --disable-convert --disable-zstd --disable-lzo --disable-zoned \
    --disable-libudev --disable-python --disable-backtrace --disable-shared \
    PKG_CONFIG=true BLKID_CFLAGS=-I"$fest/include/blkid" BLKID_LIBS=-lblkid UUID_CFLAGS=-I"$fest/include/uuid" UUID_LIBS=-luuid \
    ZLIB_CFLAGS=" " ZLIB_LIBS=-lz
  # Zig fehlt die Abfrage des Prozessors, dann rechnet mkfs.btrfs eben ohne
  # besondere Befehle
  echo 'unsigned __cpu_model[4]; int __cpu_indicator_init(void) { return 0; }' > cpu.c
  "$b/cc" -c cpu.c -o cpu.o
  make -j2 mkfs.btrfs LDFLAGS="$LDFLAGS -static -s $PWD/cpu.o"
  install -m755 "$b/mdadm/mdadm" "$b/smartmontools/smartctl" "$b/xfsprogs/mkfs/mkfs.xfs" "$b/btrfs-progs/mkfs.btrfs" "$hier/$1/"
)
baue amd64 x86_64-linux-musl & a=$!
baue arm64 aarch64-linux-musl
wait $a
cat > LIZENZEN.txt <<EOF
mdadm 4.4, smartctl (smartmontools 7.5), mkfs.xfs (xfsprogs 7.3.0) und
mkfs.btrfs (btrfs-progs 7.3) sind eigenständige Programme und stehen unter der GNU General Public License, Version 2 oder neuer:
https://www.gnu.org/licenses/old-licenses/gpl-2.0.html

Darin enthalten: libblkid (util-linux 2.41.6, LGPL-2.1-or-later), libuuid
(util-linux 2.41.6, BSD-3-Clause), liburcu 0.15.7 (LGPL-2.1-or-later), inih 62
(BSD-3-Clause), zlib 1.4 (Zlib) und musl (MIT).

Der unveränderte Quelltext liegt jeder Veröffentlichung als
bastion-VERSION-werkzeuge-quellen.tar bei, gebaut mit tools/werkzeuge.sh:
https://github.com/Dust2n/Bastion-Backup/releases
EOF
rm -r bau
