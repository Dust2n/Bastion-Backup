package rescue

import "testing"

func TestFlushVolumes(t *testing.T) {
	if err := flushVolumes(Mounted{"/fehlt": "/gibt/es/nicht", "Q:": `Q:\`}); err == nil {
		t.Error("ein Volume, das sich nicht schreiben lässt, gilt als fertig")
	}
}
