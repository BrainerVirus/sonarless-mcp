package cli

import "testing"

// scrubCases runs each case through s.Scrub.
func scrubCases(t *testing.T, s *scrubber, cases []struct{ in, want string }) {
	t.Helper()
	for _, tc := range cases {
		if got := s.Scrub(tc.in); got != tc.want {
			t.Errorf("Scrub(%q)\n = %q\nwant %q", tc.in, got, tc.want)
		}
	}
}

func TestGivenGitRemotesInTextWhenScrubbedThenTheirHostAndPathAreGone(t *testing.T) {
	s := newScrubber(scrubInput{Home: "/home/alice", User: "alice"})
	scrubCases(t, s, []struct{ in, want string }{
		{"git@corp.acme.io:payments/acme-billing.git", "<remote-1>"},
		{"origin  git@corp.acme.io:payments/other.git (fetch)", "origin  <remote-1> (fetch)"},
		{"ssh://git@git.acme.io:2222/payments/acme-billing.git", "<remote-2>"},
		{"ssh://git@corp.acme.io/payments/acme-billing.git", "<remote-1>"},
		{"deploy@build-01:repos/app.git", "<remote-3>"},
		{"git@github.com:BrainerVirus/sonarless-mcp.git", "git@github.com:BrainerVirus/sonarless-mcp.git"},
		{"git@github.com:acme-corp/payments.git", "git@github.com:<repo>"},
		{"https://github.com/acme-corp/payments/pull/3", "https://github.com/<repo>"},
		{"https://github.com/BrainerVirus/sonarless-mcp/issues/9", "https://github.com/BrainerVirus/sonarless-mcp/issues/9"},
		{"mail alice@acme.com: it broke", "mail <email>: it broke"},
		// An address on a host already numbered as a remote goes whole: the
		// host rule must not leave its local part behind.
		{"mail john.doe@Corp.Acme.io: it broke", "mail <email>: it broke"},
		{"to ops@git.acme.io", "to <email>"},
	})
}

func TestGivenNamesInAnotherCaseWhenScrubbedThenTheyAreStillReplaced(t *testing.T) {
	s := newScrubber(scrubInput{
		Home: "/home/alice-smith", User: "alice-smith", Hostname: "Alice-Laptop.Corp.Example",
	})
	scrubCases(t, s, []struct{ in, want string }{
		{"Alice-Smith runs it", "<user> runs it"},
		{`C:\Users\Alice-Smith\bin`, `C:\Users\<user>\bin`},
		{"/HOME/ALICE-SMITH/x", "~/x"},
		{"on alice-laptop.corp.example", "on <host>"},
		{"on ALICE-LAPTOP and alice-laptop.", "on <host> and <host>."},
		{"alice-smithy stays", "alice-smithy stays"},
	})
	short := newScrubber(scrubInput{Hostname: "build-07"})
	scrubCases(t, short, []struct{ in, want string }{
		{"ssh build-07.corp.acme.io failed", "ssh <host> failed"},
		{"Build-07 is slow", "<host> is slow"},
	})
}

func TestGivenIPAddressesWhenScrubbedThenOnlyLoopbackStays(t *testing.T) {
	s := newScrubber(scrubInput{})
	scrubCases(t, s, []struct{ in, want string }{
		{"link fe80::1ff:fe23:4567:890a%eth0 up", "link <ip> up"},
		{"addr 2001:db8:85a3::8a2e:370:7334, ok", "addr <ip>, ok"},
		{"[2001:db8::1]:9000", "[<ip>]:9000"},
		{"public 8.8.4.4 and 10.0.0.7", "public <ip> and <ip>"},
		{"mapped ::ffff:192.0.2.1 here", "mapped <ip> here"},
		{"[::FFFF:198.51.100.7]:443", "[<ip>]:443"},
		{"mapped loopback ::ffff:127.0.0.1", "mapped loopback ::ffff:127.0.0.1"},
		{"loopback ::1 and 127.0.0.1:9000", "loopback ::1 and 127.0.0.1:9000"},
		{"at 18:16:33 and 12:34:56:78", "at 18:16:33 and 12:34:56:78"},
		{`{"id":"port.server","summary":"127.0.0.1:9234 free"}`, `{"id":"port.server","summary":"127.0.0.1:9234 free"}`},
		{"version 2.0.0", "version 2.0.0"},
	})
}

func TestGivenTheProjectDirectoryInAForeignPathWhenScrubbedThenItsNameIsGone(t *testing.T) {
	s := newScrubber(scrubInput{Home: "/home/alice", User: "alice", ProjectRoots: []string{"/home/alice/work/payments-api"}})
	scrubCases(t, s, []struct{ in, want string }{
		{`C:\Users\alice\work\payments-api\src`, `C:\Users\<user>\work\<project>\src`},
		{"~/.claude/projects/-home-alice-work-payments-api/x.jsonl", "~/.claude/projects/-home-<user>-work-<project>/x.jsonl"},
		{"/mnt/c/work/payments-api", "/mnt/c/work/<project>"},
		{"the payments-api-v2 dir", "the payments-api-v2 dir"},
	})
}

// Go's \b and [A-Za-z] are ASCII-only: an address or a git remote with an
// accented letter must still go whole, not leave a prefix or its host behind.
func TestGivenNonASCIIAddressesWhenScrubbedThenTheyGoWhole(t *testing.T) {
	s := newScrubber(scrubInput{})
	scrubCases(t, s, []struct{ in, want string }{
		{"ÁLVARO@Ñandú.com", "<email>"},
		{"José@Ácme.com", "<email>"},
		{"jose.garcía@empresa.es", "<email>"},
		{"Ünal.Öz@sub.example.com", "<email>"},
		{"de jose.garcía@empresa.es: falla", "de <email>: falla"},
		{"(Ünal.Öz@sub.example.com)", "(<email>)"},
		{"josé@git.acme.io:pagos/app.git", "<remote-1>"},
		{"deploy@servidor-ñandú:repos/app.git", "<remote-2>"},
		{"josé@github.com:BrainerVirus/sonarless-mcp.git", "josé@github.com:BrainerVirus/sonarless-mcp.git"},
		{"version 2.0.0@1.2.3", "version 2.0.0@1.2.3"},
	})
}
