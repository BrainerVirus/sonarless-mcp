//go:build !verifierblob || !((linux || darwin || windows) && (amd64 || arm64))

package update

// verifierBlob is empty without the verifierblob build tag: this build cannot
// verify release signatures, so it installs no signed release (see
// HasVerifier).
var verifierBlob string
