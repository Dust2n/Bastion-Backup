package agent

import (
	"reflect"
	"runtime"
	"testing"

	"bastion/internal/proto"
)

func TestImageSkips(t *testing.T) {
	skip, ex := imageSkips(proto.BackupParams{SkipVolumes: []string{"E:"}, Excludes: []string{"F:", "*.tmp", "F:\\*"}})
	if runtime.GOOS == "windows" {
		if !reflect.DeepEqual(skip, []string{"E:", "F:", "F:"}) || !reflect.DeepEqual(ex, []string{"*.tmp"}) {
			t.Fatalf("%v %v", skip, ex)
		}
	} else if !reflect.DeepEqual(skip, []string{"E:"}) || len(ex) != 3 {
		t.Fatalf("%v %v", skip, ex)
	}
}
