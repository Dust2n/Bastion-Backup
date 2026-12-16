package platform

import (
	"testing"
)

var f7885, f10245 = 78.85, 1024.5

var mib10245 = int64(f10245 * (1 << 20))

var gib7885 = int64(f7885 * (1 << 30))

// output of acrocmd 16 on a German Windows Server 2025
const acronisContent = "type: disk\r\nDisk 1\t\\Device\\00000024\t\t80 GB\tPS_GPT\t4F8BA15C-4553-44DD-ACD0-0C2BF9767CC9\r\n" +
	"1-1\tSYSTEM\tPri,Boot\t260 MB\tFAT 32\t3EB4E612-5295-4241-90C6-57410E8B4EEF\r\n" +
	"1-3\tWindows (C:)\tPri,Sys\t78,85 GB\tNTFS\t36210B08-3AC1-406C-A828-799EC620B80C\r\n\r\nThe operation completed successfully.\r\n"

func TestParseAcronis(t *testing.T) {
	bs := parseAcronisBackups("24CB50B4-BB96-4597-BD32-21C9CD032B15\tfull\tfalse\t15.12.2026 21:47:20\t19.588.874.240 Bytes\t\r\n" +
		"11111111-BB96-4597-BD32-21C9CD032B15\tincremental\tfalse\t16.12.2026 21:47:20\t1.024 Bytes\t\r\n\r\nThe operation completed successfully.\r\n")
	b, err := newestAcronisBackup(bs)
	if err != nil || len(bs) != 2 || b.ID != "11111111-BB96-4597-BD32-21C9CD032B15" || b.Time.Day() != 16 {
		t.Fatalf("%v %+v", err, bs)
	}

	disks, err := parseAcronisContent(acronisContent)
	if err != nil || len(disks) != 1 || disks[0].Style != "GPT" || disks[0].Size != 80<<30 || len(disks[0].Parts) != 2 {
		t.Fatalf("%v %+v", err, disks)
	}
	c := disks[0].Parts[1]
	if c.Letter != "C" || c.Label != "Windows" || c.FS != "ntfs" || c.Number != 3 || c.Size != gib7885 {
		t.Fatalf("%+v", c)
	}
	if e := disks[0].Parts[0]; e.FS != "fat32" || e.Letter != "" || e.Size != 260<<20 {
		t.Fatalf("%+v", e)
	}

	exact := map[string][2]int64{"1-3": {84664123392, 60 << 30}}
	view := acronisLayout(disks, exact)
	m := buildLayout(view, "C:")
	d := m.Disks[0]
	if d.Style != "gpt" || len(d.Partitions) != 2 {
		t.Fatalf("%+v", d)
	}
	esp, sys := d.Partitions[0], d.Partitions[1]
	if esp.Role != "esp" || esp.Offset != 1<<20 || sys.Role != "system" || sys.Volume != "C:" || sys.Offset != 277<<20 || sys.Size != 84664123392 || sys.Used != 84664123392-60<<30 {
		t.Fatalf("ESP %+v System %+v", esp, sys)
	}
}

func TestAcronisSizeAndArgs(t *testing.T) {
	for in, want := range map[string]int64{"80 GB": 80 << 30, "78,85 GB": gib7885, "1.024,5 MB": mib10245,
		"1,024.5 MB": mib10245, "19.588.874.240 Bytes": 19588874240, "": 0} {
		if got := parseAcronisSize(in); got != want {
			t.Errorf("%q: %d, erwartet %d", in, got, want)
		}
	}
	args, err := acronisArgs(AcronisArchive{Path: `\\nas\backup\PC1\PC1.tibx`, User: `NAS\backup`, Password: "geheim", ArchivePassword: "x"})
	want := []string{`--loc=\\nas\backup\PC1`, `--credentials=NAS\backup,geheim`, "--arc=PC1.tibx", "--password=x"}
	if err != nil || len(args) != 4 {
		t.Fatalf("%v %v", err, args)
	}
	for i := range want {
		if args[i] != want[i] {
			t.Fatalf("%v", args)
		}
	}
	if _, err := acronisArgs(AcronisArchive{Path: `\\nas\b\PC1.tibx`, User: "u", Password: "a,b"}); err == nil {
		t.Fatal("Komma im Passwort angenommen")
	}
}
