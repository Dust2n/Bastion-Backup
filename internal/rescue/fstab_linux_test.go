package rescue

import "testing"

func TestRewriteFstab(t *testing.T) {
	in := `# /etc/fstab
PARTUUID=f9065ed7-f78e-422b-8648-8cfb8fe6377f / ext4 rw,discard,errors=remount-ro,x-systemd.growfs 0 1
PARTUUID=083b0276-e603-4f0b-a94e-727e30dcf611 /boot/efi vfat defaults,umask=077 0 2
LABEL=daten /daten ext4 defaults,nofail 0 2
PARTLABEL=swap none swap sw 0 0
`
	out, changed := rewriteFstab(in, map[string]string{"/": "0b1c7a9e-1111-2222-3333-444455556666", "/boot/efi": "A1B2-C3D4", "/daten": "x"})
	want := `# /etc/fstab
UUID=0b1c7a9e-1111-2222-3333-444455556666 / ext4 rw,discard,errors=remount-ro,x-systemd.growfs 0 1
UUID=A1B2-C3D4 /boot/efi vfat defaults,umask=077 0 2
LABEL=daten /daten ext4 defaults,nofail 0 2
PARTLABEL=swap none swap sw 0 0
`
	if !changed || out != want {
		t.Fatalf("%v\n%s", changed, out)
	}
	if _, changed := rewriteFstab("UUID=a / ext4 defaults 0 1\n", map[string]string{"/": "a"}); changed {
		t.Fatal("unnötig geändert")
	}
}
