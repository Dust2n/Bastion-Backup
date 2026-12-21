//go:build !linux

package server

import "errors"

func readLoad() (loadReading, error) {
	return loadReading{}, errors.New("nur unter Linux")
}
