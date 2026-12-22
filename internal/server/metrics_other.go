//go:build !linux

package server

import "errors"

func readLoad() (loadReading, error) {
	return loadReading{}, errors.New("nur unter Linux")
}

// totalMemory returns the size of the main memory, 0 if unknown.
func totalMemory() int64 { return 0 }
