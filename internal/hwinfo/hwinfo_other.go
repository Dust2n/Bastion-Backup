//go:build !linux && !windows

package hwinfo

import (
	"runtime"
)

func collect() Hardware { return Hardware{} }

func Environment() string { return runtime.GOOS }
