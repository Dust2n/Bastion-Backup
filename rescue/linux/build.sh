#!/bin/bash
# Erstellt das Bastion-Rettungssystem für Linux: Kernel + Initramfs (komplett
# im RAM) und daraus eine ISO. Sie liegt dem Server-Paket bei. Adresse und
# Zertifikat trägt der Server beim Herunterladen ein, wo medium.json es sagt.
#
# Voraussetzungen (Debian/Ubuntu):
#   debootstrap debian-archive-keyring cpio zstd grub-common grub-pc-bin xorriso mtools
#
# Beispiel:
#   sudo ./build.sh --agent ../../dist/linux-amd64/bastion-agent --out ./out
#
# --basis DATEI hebt das Debian-System auf und nimmt es beim nächsten Mal wieder.
set -euo pipefail

AGENT="" BASIS="" OUT="./out" SUITE="bookworm" MIRROR="http://deb.debian.org/debian"
while [ $# -gt 0 ]; do
  case "$1" in
    --agent) AGENT="$2"; shift 2 ;;
    --out) OUT="$2"; shift 2 ;;
    --basis) BASIS="$2"; shift 2 ;;
    --suite) SUITE="$2"; shift 2 ;;
    --mirror) MIRROR="$2"; shift 2 ;;
    *) echo "unbekannte Option $1"; exit 2 ;;
  esac
done
[ "$(id -u)" = 0 ] || { echo "Bitte als root ausführen"; exit 1; }
[ -n "$AGENT" ] && [ -f "$AGENT" ] || { echo "--agent fehlt"; exit 1; }
[ -f /usr/lib/grub/i386-pc/boot_hybrid.img ] || { echo "GRUB für BIOS fehlt (apt install grub-pc-bin)"; exit 1; }
# Ohne diese Schlüssel prüft debootstrap die Herkunft der Pakete nicht
KEYS=/usr/share/keyrings/debian-archive-keyring.gpg
[ -f "$KEYS" ] || { echo "Schlüssel von Debian fehlen (apt install debian-archive-keyring)"; exit 1; }
for t in debootstrap cpio zstd grub-mkimage xorriso mformat; do command -v $t >/dev/null || { echo "$t fehlt. Siehe Voraussetzungen oben in dieser Datei"; exit 1; }; done

WORK=$(mktemp -d /tmp/bastion-rescue.XXXX)
ROOT="$WORK/root" NETZ="$WORK/netz"
BAU="$WORK/bau" HIER=$(cd "$(dirname "$0")" && pwd)
trap 'umount "$ROOT/dev/null" "$BAU/dev/null" "$BAU/proc" 2>/dev/null || true; rm -rf --one-file-system "$WORK"' EXIT
BOOT="$WORK/boot"
mkdir -p "$OUT"

if [ -f "$BASIS" ]; then
  echo "== Aufgehobenes Basissystem"
  tar --zstd -C "$WORK" -xpf "$BASIS"
else
  echo "== Basissystem ($SUITE)"
  debootstrap --variant=minbase --keyring="$KEYS" --components=main,non-free-firmware \
    --include=udev,kmod,util-linux,fdisk,gdisk,parted,e2fsprogs,xfsprogs,btrfs-progs,dosfstools,exfatprogs,lvm2,mdadm,isc-dhcp-client,iproute2,ca-certificates,efibootmgr,procps,psmisc,busybox,zstd,firmware-linux-free,kbd,console-setup,cifs-utils,nfs-common,ntfs-3g,cryptsetup-bin \
    "$SUITE" "$ROOT" "$MIRROR"

  echo "== Signierter Starter"
  # apt prüft Signaturen nur mit /dev/null, unter /tmp sind Gerätedateien oft gesperrt
  mount --bind /dev/null "$ROOT/dev/null"
  chroot "$ROOT" sh -c 'cd /tmp && apt-get -qq update && apt-get -qq download shim-signed grub-efi-amd64-signed shim-helpers-amd64-signed' 2>/dev/null
  for d in "$ROOT"/tmp/*.deb; do
    dpkg-deb -W --showformat='${Package} ${Version} ${source:Package} ${source:Version}\n' "$d" >> "$WORK/pakete"
    dpkg-deb -x "$d" "$BOOT"
    rm "$d"
  done

  # Erst das GRUB aus Debian 13 kann HTTP und findet den Server auch dann, wenn
  # ein anderer Rechner die Adressen vergibt. iPXE ist für das alte BIOS
  echo "== Starter für das Netz"
  echo "deb $MIRROR trixie main" > "$ROOT/etc/apt/sources.list.d/trixie.list"
  chroot "$ROOT" sh -c 'cd /tmp && apt-get -qq update && apt-get -qq download shim-signed/trixie grub-efi-amd64-signed/trixie ipxe/trixie'
  for d in "$ROOT"/tmp/*.deb; do
    dpkg-deb -W --showformat='${Package} ${Version} ${source:Package} ${source:Version}\n' "$d" >> "$WORK/pakete"
    dpkg-deb -x "$d" "$NETZ"
    rm "$d"
  done

  # Der neueste Kernel, den Debian für Secure Boot signiert, für neue Hardware.
  # Die Werkzeuge bleiben bei $SUITE: Neuere formatieren ext4 und XFS so, dass
  # ein älteres Linux sein zurückgespieltes Laufwerk nicht mehr lesen kann.
  # firmware-…: Netzwerk- und Speicherkarten (Broadcom, QLogic, Intel, Realtek)
  echo "== Kernel"
  echo "deb $MIRROR trixie-backports main non-free-firmware" > "$ROOT/etc/apt/sources.list.d/trixie.list"
  chroot "$ROOT" sh -ec 'cd /tmp && apt-get -qq update
    braucht() { apt-cache show "$1" | sed -n "/^Depends:/{s/^Depends: //;s/ ([^)]*)//g;s/, */\n/g;p;q}"; }
    bild=$(braucht linux-image-amd64/trixie-backports | grep "^linux-image-[0-9]")
    teile=$(braucht "$bild" | grep -E "^linux-(binary|modules)-[0-9]" || true)
    set -- $bild $teile
    for p in bnx2 bnx2x realtek qlogic intel-misc misc-nonfree; do set -- "$@" "firmware-$p/trixie-backports"; done
    apt-get -qq download "$@"'
  rm "$ROOT/etc/apt/sources.list.d/trixie.list"
  umount "$ROOT/dev/null"
  for d in "$ROOT"/tmp/*.deb; do
    dpkg-deb -W --showformat='${Package} ${Version} ${source:Package} ${source:Version}\n' "$d" >> "$WORK/pakete"
    # /lib ist ein Verweis auf /usr/lib und muss es bleiben
    dpkg-deb --fsys-tarfile "$d" | tar -C "$ROOT" --keep-directory-symlink -xpf -
    rm "$d"
  done
  chroot "$ROOT" depmod "$(ls "$ROOT/lib/modules")"
  rm -rf "$ROOT"/var/cache/apt/* "$ROOT"/var/lib/apt/lists/*

  # Das Paket von Debian mit seinen Sicherheitsupdates, nur mit unserem Patch
  echo "== ntfs-3g mit Patch"
  cp -a "$ROOT" "$BAU"
  mount --bind /dev/null "$BAU/dev/null"
  mount -t proc proc "$BAU/proc"
  for q in deb deb-src; do
    echo "$q $MIRROR $SUITE main"
    echo "$q http://security.debian.org/debian-security $SUITE-security main"
  done > "$BAU/etc/apt/sources.list"
  cp "$HIER/ntfs-3g.patch" "$BAU/"
  chroot "$BAU" sh -ec '
    export DEBIAN_FRONTEND=noninteractive DEB_BUILD_OPTIONS="nocheck noautodbgsym parallel=$(nproc)"
    apt-get -qq update
    apt-get -qq install --no-install-recommends dpkg-dev patch
    apt-get -qq build-dep --no-install-recommends ntfs-3g
    mkdir /quelle && cd /quelle && apt-get -qq source ntfs-3g
    cd ntfs-3g-*/ && patch -p1 < /ntfs-3g.patch
    v=$(dpkg-parsechangelog -S Version)
    sed -i "1s/($v)/($v+bastion1)/" debian/changelog
    dpkg-buildpackage -b -uc -us
    rm -rf /debs && mkdir /debs && cp ../ntfs-3g_*.deb ../libntfs-3g8*_*.deb /debs'
  umount "$BAU/dev/null" "$BAU/proc"
  cp "$BAU"/debs/*.deb "$ROOT/tmp/"
  mount --bind /dev/null "$ROOT/dev/null"
  chroot "$ROOT" sh -ec 'dpkg -i /tmp/*.deb && rm /tmp/*.deb'
  umount "$ROOT/dev/null"
  mkdir -p "$WORK/quellen"
  cp "$BAU"/quelle/*.dsc "$BAU"/quelle/*.tar.* "$BAU/ntfs-3g.patch" "$WORK/quellen/"
  rm -rf --one-file-system "$BAU"
  if [ -n "$BASIS" ]; then
    tar --zstd -C "$WORK" --one-file-system -cpf "$BASIS.neu" root boot netz pakete quellen
    mv "$BASIS.neu" "$BASIS"
  fi
fi

echo "== Bastion einrichten"
install -D -m 755 "$AGENT" "$ROOT/opt/bastion/bastion-agent"
mkdir -p "$ROOT/etc/bastion"
echo "bastion-rescue" > "$ROOT/etc/hostname"
# deutsches Tastaturlayout
sed -i 's/^XKBLAYOUT=.*/XKBLAYOUT="de"/' "$ROOT/etc/default/keyboard" 2>/dev/null || true

cat > "$ROOT/init" <<'EOF'
#!/bin/sh
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
mount -t proc proc /proc
mount -t sysfs sys /sys
mount -t devtmpfs dev /dev
mkdir -p /dev/pts /run/lock /tmp
mount -t devpts devpts /dev/pts
mount -t tmpfs tmpfs /run
[ -d /sys/firmware/efi/efivars ] && mount -t efivarfs efivarfs /sys/firmware/efi/efivars
/lib/systemd/systemd-udevd --daemon >/dev/null 2>&1
udevadm trigger --action=add
udevadm settle --timeout=30
setupcon -k >/dev/null 2>&1 || loadkeys de >/dev/null 2>&1
# UTF-8 on the console: umlauts and frame lines of the menu
for t in /dev/tty1 /dev/console; do kbd_mode -u -C "$t" 2>/dev/null; printf '\033%%G' > "$t" 2>/dev/null; done

echo "Bastion Rettungssystem – Netzwerk wird eingerichtet ..."
ip link set lo up
IFACES=$(ls /sys/class/net | grep -v '^lo$')
for i in $IFACES; do ip link set "$i" up; done
# Offline (no card, no cable): do not wait for an address. A link needs a few seconds to come up
LINKS=""
for n in 1 2 3 4 5 6 7 8; do
  LINKS=$(for i in $IFACES; do [ "$(cat "/sys/class/net/$i/carrier" 2>/dev/null)" = 1 ] && echo "$i"; done)
  [ -z "$IFACES" ] || [ -n "$LINKS" ] && break
  sleep 1
done
if [ -n "$LINKS" ]; then
  # dhclient (Debian) has no -timeout option: limit the try with timeout(1)
  timeout 40 dhclient -1 $IFACES >/dev/null 2>&1 || echo "Warnung: keine IP-Adresse per DHCP erhalten"
else
  echo "Kein Netzwerkkabel erkannt, weiter ohne Netzwerk"
fi

S=""; F=""; AUTO=""
for a in $(cat /proc/cmdline); do
  case "$a" in
    bastion.server=*) S="${a#*=}" ;;
    bastion.fp=*) F="${a#*=}" ;;
    bastion.auto=1) AUTO="--auto" ;;
  esac
done
[ -n "$S" ] && printf '{"server":"%s","fingerprint":"%s"}\n' "$S" "$F" > /etc/bastion/rescue.json

while true; do
  setsid -c /opt/bastion/bastion-agent rescue $AUTO </dev/tty1 >/dev/tty1 2>&1
  AUTO=""
  echo "Bastion beendet. Shell für Diagnose ('exit' führt zurück ins Menü, dort steht der Neustart)." >/dev/tty1
  setsid -c /bin/sh </dev/tty1 >/dev/tty1 2>&1
done
EOF
chmod 755 "$ROOT/init"

# Welche Pakete enthalten sind, unter welchen Lizenzen und wo ihre Quellen liegen
ISOD="$WORK/iso" EFI="$WORK/efi.img"
mkdir -p "$ISOD/boot/grub" "$ISOD/EFI/BOOT" "$ISOD/.disk" "$ISOD/lizenzen"
dpkg-query --admindir="$ROOT/var/lib/dpkg" -W --showformat='${Package} ${Version} ${source:Package} ${source:Version}\n' >> "$WORK/pakete"
{
  echo "Dieses Medium enthält Pakete von Debian. Zu jedem stehen hier"
  echo "Name, Version, Quellpaket und dessen Version. Die Quellen gibt es dauerhaft unter"
  echo "https://snapshot.debian.org/package/QUELLPAKET/VERSION/"
  echo "ntfs-3g ist mit ntfs-3g.patch geändert, sein Quelltext liegt im Ordner quellen."
  echo
  LC_ALL=C sort "$WORK/pakete"
  echo
  echo "Der Starter für altes BIOS stammt aus grub-pc-bin $(dpkg-query -W -f '${Version}' grub-pc-bin) von $(. /etc/os-release; echo "$PRETTY_NAME")."
} > "$ISOD/lizenzen/PAKETE.txt"
mkdir "$WORK/doc"
for d in "$ROOT" "$BOOT" "$NETZ"; do (cd "$d/usr/share/doc" && find . -name 'copyright*' ! -type d -exec cp --parents -L -t "$WORK/doc" {} + 2>/dev/null) || true; done
cp -r "$ROOT/usr/share/common-licenses" "$WORK/doc/"
cp -r "$WORK/quellen" "$ISOD/lizenzen/"
tar -C "$WORK/doc" --sort=name --owner=0 --group=0 -czf "$ISOD/lizenzen/lizenzen.tar.gz" .

echo "== Verkleinern"
rm -rf "$ROOT"/usr/share/doc/* "$ROOT"/usr/share/man/* "$ROOT"/usr/share/info/* "$ROOT"/var/cache/apt/* "$ROOT"/var/lib/apt/lists/*
find "$ROOT/usr/share/locale" -mindepth 1 -maxdepth 1 ! -name 'de*' ! -name 'en*' -exec rm -rf {} + 2>/dev/null || true

KVER=$(ls "$ROOT/lib/modules" | head -n1)
mv "$ROOT/usr/lib/modules/$KVER/vmlinuz" "$OUT/linux-vmlinuz"
rm -rf "$ROOT/boot"/*

install -Dm644 "$NETZ/usr/lib/shim/shimx64.efi.signed" "$OUT/pxe/shimx64.efi"
install -Dm644 "$NETZ/usr/lib/grub/x86_64-efi-signed/grubnetx64.efi.signed" "$OUT/pxe/grubx64.efi"
install -Dm644 "$NETZ/usr/lib/ipxe/undionly.kpxe" "$OUT/pxe/undionly.kpxe"

echo "== Initramfs packen"
(cd "$ROOT" && find . -xdev | cpio -o -H newc --quiet | zstd -T0 -15 -q) > "$OUT/linux-initrd.img"

echo "== ISO"
ISO="$OUT/bastion-rescue-linux.iso"
cp "$OUT/linux-vmlinuz" "$ISOD/boot/vmlinuz"
cp "$OUT/linux-initrd.img" "$ISOD/boot/initrd.img"
# Daran erkennt GRUB das Medium
echo "Bastion Rettungssystem" > "$ISOD/.disk/info"
# @BASTION@ ersetzt der Server, die Leerzeichen am Ende lassen ihm Platz dafür
cat > "$WORK/grub.cfg" <<EOF
set timeout=5
menuentry "Bastion Rettungssystem" {
  linux /boot/vmlinuz quiet @BASTION@
  initrd /boot/initrd.img
}
EOF
printf '%-4096s' "$(cat "$WORK/grub.cfg")" > "$ISOD/boot/grub/grub.cfg"
# UEFI, auch mit Secure Boot. Die Dateien stehen doppelt da: Als Partition
# für CD und USB-Stick, im Dateisystem für Ventoy
cp "$BOOT/usr/lib/shim/shimx64.efi.signed" "$ISOD/EFI/BOOT/BOOTX64.EFI"
cp "$BOOT/usr/lib/shim/mmx64.efi.signed" "$ISOD/EFI/BOOT/mmx64.efi"
cp "$BOOT/usr/lib/grub/x86_64-efi-signed/gcdx64.efi.signed" "$ISOD/EFI/BOOT/grubx64.efi"
truncate -s 8M "$EFI"
mformat -i "$EFI" -T 16384 -h 64 -s 32 ::
mcopy -s -i "$EFI" "$ISOD/EFI" ::
# Altes BIOS
grub-mkimage -O i386-pc-eltorito -p /boot/grub -o "$ISOD/boot/grub/bios.img" \
  biosdisk iso9660 linux normal configfile search search_fs_file part_gpt part_msdos all_video test echo
xorriso -as mkisofs -quiet -R -J -V BASTION -o "$ISO" \
  -b boot/grub/bios.img -no-emul-boot -boot-load-size 4 -boot-info-table --grub2-boot-info \
  --grub2-mbr /usr/lib/grub/i386-pc/boot_hybrid.img -partition_offset 16 --mbr-force-bootable \
  -append_partition 2 0xef "$EFI" -appended_part_as_gpt \
  -eltorito-alt-boot -e --interval:appended_partition_2:all:: -no-emul-boot "$ISOD"

# Wo die Dateien in der ISO liegen, je Anfang und Länge
stelle() {
  local lage
  lage=$(xorriso -indev "$ISO" -find "/$1" -exec report_lba 2>/dev/null | awk -F'[:,]' '/^File data lba/ {print $3 * 2048 ", " $5 + 0}')
  cmp <(tail -c +$((${lage%,*} + 1)) "$ISO" | head -c "${lage#*, }") "$ISOD/$1" >&2 || return 1
  echo "[$lage]"
}
version=$("$AGENT" version)
config=$(stelle boot/grub/grub.cfg)
kernel=$(stelle boot/vmlinuz)
initrd=$(stelle boot/initrd.img)
printf '{"agent":"%s","built":%s,"config":%s,"kernel":%s,"initrd":%s}\n' \
  "$version" "$(date +%s)" "$config" "$kernel" "$initrd" > "$OUT/medium.json"

ls -lh "$OUT"/pxe/* "$OUT"/linux-vmlinuz "$OUT"/linux-initrd.img "$OUT"/bastion-rescue-linux.iso
cat "$OUT/medium.json"
echo "Fertig. Hinweis: Das Rettungssystem läuft komplett im RAM und benötigt mindestens 2 GB Arbeitsspeicher."
