//go:build verifierblob

package update

import _ "embed" // the verifier helper

// verifierBlob is cmd/sonarless-mcp-verify for this platform, gzip-compressed
// (scripts/verifier-blobs.sh). Unused until an upgrade, so its pages are
// never read by other commands.
//
//go:embed verifierblob/sonarless-mcp-verify_windows_arm64.gz
var verifierBlob string
