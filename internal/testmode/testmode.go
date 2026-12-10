// Package testmode tells production code it runs inside a `go test` binary,
// so it can refuse what a test must never do for real (run the user's docker,
// start the test binary as a daemon). testing.Testing() is false in every
// other build; importing testing registers no flags (they are added by
// testing.MainStart), so release binaries behave the same.
package testmode

import "testing"

// Active reports whether this process is a test binary.
func Active() bool { return testing.Testing() }
