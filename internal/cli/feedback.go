package cli

import (
	"bufio"
	"bytes"
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/url"
	"os"
	"os/exec"
	"os/user"
	"path/filepath"
	"runtime"
	"slices"
	"strings"
	"time"

	"github.com/spf13/cobra"

	"github.com/BrainerVirus/sonarless-mcp/internal/config"
	"github.com/BrainerVirus/sonarless-mcp/internal/remote"
	"github.com/BrainerVirus/sonarless-mcp/internal/update"
)

// Feedback kinds; security reports never go to a public issue.
var feedbackKinds = []string{"bug", "question", "idea", "security"}

const (
	issueRepoURL = "https://github.com/" + update.Repo
	advisoryURL  = issueRepoURL + "/security/advisories/new"
	// maxIssueURL is the longest prefilled issues/new URL feedback opens;
	// longer ones are cut by browsers or GitHub, so the body goes to a file.
	maxIssueURL = 8000
)

// endOfIssue follows the printed body (which ends in a newline).
const endOfIssue = "(end of the issue)"

// feedbackInput is what the user says.
type feedbackInput struct {
	Kind, Title, Actual, Expected string
}

// feedbackDeps is what feedback reaches outside itself; tests replace it.
type feedbackDeps struct {
	// look finds a program on PATH; run runs it with stdin.
	look func(name string) (string, error)
	run  func(ctx context.Context, stdin, name string, args ...string) (string, error)
	// open opens a URL in the browser.
	open    func(u string) error
	doctor  func(ctx context.Context) string // the doctor report as JSON
	scrub   *scrubber
	build   buildInfo
	saveDir string // where a body too long for a URL is saved
	now     func() time.Time
}

var newFeedbackDeps = func(e *env) *feedbackDeps {
	return &feedbackDeps{
		look:    exec.LookPath,
		run:     runProgram,
		open:    openBrowser,
		doctor:  func(ctx context.Context) string { return doctorJSON(ctx, e) },
		scrub:   machineScrubber(e),
		build:   currentBuild(),
		saveDir: e.cfg.CacheDir,
		now:     time.Now,
	}
}

// runProgram runs name with args and stdin and returns its output.
func runProgram(ctx context.Context, stdin, name string, args ...string) (string, error) {
	cmd := exec.CommandContext(ctx, name, args...)
	cmd.Stdin = strings.NewReader(stdin)
	out, err := cmd.CombinedOutput()
	if err != nil {
		return string(out), fmt.Errorf("%s %s: %w: %s", filepath.Base(name), strings.Join(args, " "), err, strings.TrimSpace(string(out)))
	}
	return string(out), nil
}

// machineScrubber knows this machine's home, user and host names, the
// local and remote tokens, the project and the remotes.
func machineScrubber(e *env) *scrubber {
	in := scrubInput{}
	in.Home, _ = os.UserHomeDir()
	if u, err := user.Current(); err == nil {
		in.User = u.Username[strings.LastIndex(u.Username, `\`)+1:] // DOMAIN\user on Windows
	}
	if in.User == "" {
		in.User = cmpOr(os.Getenv("USER"), os.Getenv("USERNAME"))
	}
	in.Hostname, _ = os.Hostname()
	gw, _ := os.ReadFile(e.cfg.GatewayTokenFile())
	in.Secrets = []string{e.server.ReadToken(), string(gw), os.Getenv(config.GatewayTokenEnv)}
	if p := e.cfg.Get(config.AdminPass); p != "admin" {
		in.Secrets = append(in.Secrets, p)
	}
	rs, _ := remote.Load(e.cfg)
	for _, r := range rs {
		in.RemoteNames = append(in.RemoteNames, r.Name)
		if u, err := url.Parse(r.URL); err == nil {
			in.RemoteHosts = append(in.RemoteHosts, u.Hostname())
		}
		tok, _ := remote.Token(e.cfg, r.Name)
		in.Secrets = append(in.Secrets, tok)
	}
	if p := e.project; p != nil {
		in.ProjectRoots = []string{p.Root}
		in.ProjectKeys = []string{p.Key, p.Name}
	}
	return newScrubber(in)
}

func cmpOr(vals ...string) string {
	for _, v := range vals {
		if v != "" {
			return v
		}
	}
	return ""
}

func openBrowser(u string) error {
	var cmd *exec.Cmd
	switch runtime.GOOS {
	case "darwin":
		cmd = exec.Command("open", u)
	case "windows":
		cmd = exec.Command("rundll32", "url.dll,FileProtocolHandler", u)
	default:
		cmd = exec.Command("xdg-open", u)
	}
	return cmd.Start()
}

func feedbackCommand() *cobra.Command {
	var in feedbackInput
	var yes, dryRun bool
	cmd := &cobra.Command{
		Use:   "feedback",
		Short: "Report a bug, ask a question or suggest an idea on GitHub (shows exactly what is sent first)",
		Long: `Draft a GitHub issue for ` + update.Repo + `: a title, the kind, what
happened and what you expected, the sonarless-mcp version, OS and
architecture, and the ` + "`sonarless-mcp doctor --json`" + ` report. Without the flags it asks
for them in a terminal.

Before anything leaves the machine the draft is scrubbed: the home directory
becomes ~, your user and host names (in any case), the project's path, folder
and key, remote names in the doctor report, git remotes and the host of every
URL other than localhost and github.com become placeholders, and tokens,
passwords, e-mail addresses and IP addresses other than loopback are removed.
A host or remote name you type yourself is not recognized, so check the
printed title and body: they are exactly what is sent, then it asks y/N;
without a terminal --yes is required, and --dry-run only prints.

It posts with the GitHub CLI (` + "`gh issue create`" + `) when gh is installed and
logged in; otherwise it opens the prefilled issue page in the browser. A body
too long for a URL is saved to a file for you to paste.

Security problems are never posted publicly: --kind security prints the link
to report one privately instead.`,
		Example: `  sonarless-mcp feedback
  sonarless-mcp feedback --kind bug --title "scan fails on Gradle 9" --actual "..." --expected "..."
  sonarless-mcp feedback --kind idea --title "..." --dry-run`,
		Args: cobra.NoArgs,
		RunE: func(cmd *cobra.Command, _ []string) error {
			if in.Kind == "security" {
				return refuseSecurity(cmd.OutOrStdout())
			}
			e, err := load("", true)
			if err != nil {
				return err
			}
			return runFeedback(cmd.Context(), cmd.InOrStdin(), cmd.OutOrStdout(), newFeedbackDeps(e), in, yes, dryRun)
		},
	}
	cmd.Flags().StringVar(&in.Kind, "kind", "", "bug, question or idea (security: prints the private advisory link)")
	cmd.Flags().StringVar(&in.Title, "title", "", "the issue title")
	cmd.Flags().StringVar(&in.Actual, "actual", "", "what happened (bug), or the question or idea in detail")
	cmd.Flags().StringVar(&in.Expected, "expected", "", "what you expected to happen (bug)")
	cmd.Flags().BoolVarP(&yes, "yes", "y", false, "send without asking (required without a terminal)")
	cmd.Flags().BoolVar(&dryRun, "dry-run", false, "print exactly what would be sent, send nothing")
	return cmd
}

func refuseSecurity(w io.Writer) error {
	fmt.Fprintf(w, "Security problems are reported privately, never in a public issue:\n  %s\n(see SECURITY.md). feedback does not post them.\n", advisoryURL)
	return errors.New("refusing to post a security report publicly; use the private advisory link above")
}

func runFeedback(ctx context.Context, in io.Reader, out io.Writer, d *feedbackDeps, fi feedbackInput, yes, dryRun bool) error {
	br := bufio.NewReader(in)
	if err := askFeedback(br, out, &fi); err != nil {
		return err
	}
	if fi.Kind == "security" {
		return refuseSecurity(out)
	}
	dctx, cancel := context.WithTimeout(ctx, doctorTimeout+time.Second)
	report := d.doctor(dctx)
	cancel()
	title, body := draftIssue(fi, d.build, report, d.scrub)

	fmt.Fprintf(out, "This is exactly what would be sent to %s as a new issue:\n\n", issueRepoURL)
	fmt.Fprintf(out, "Title: %s\n\n%s%s\n\n", title, body, endOfIssue)
	fmt.Fprintln(out, "Placeholders replace what was recognized; a host or remote name you typed may remain: check the text above before sending.")
	if dryRun {
		fmt.Fprintln(out, "--dry-run: nothing was sent.")
		return nil
	}
	ok, err := confirm(br, out, "Send it?", yes)
	if err != nil {
		return err
	}
	if !ok {
		fmt.Fprintln(out, "Nothing was sent.")
		return nil
	}
	return postIssue(ctx, out, d, title, body)
}

// askFeedback fills what the flags left out from a terminal, or fails
// without one.
func askFeedback(br *bufio.Reader, w io.Writer, fi *feedbackInput) error {
	tty := stdinIsTTY()
	ask := func(prompt string) string {
		fmt.Fprint(w, prompt)
		line, _ := br.ReadString('\n')
		return strings.TrimSpace(line)
	}
	if fi.Kind == "" {
		fi.Kind = "bug"
		if tty {
			if k := strings.ToLower(ask("Kind (bug, question, idea, security) [bug]: ")); k != "" {
				fi.Kind = k
			}
		}
	}
	if !slices.Contains(feedbackKinds, fi.Kind) {
		return fmt.Errorf("unknown --kind %q (want %s)", fi.Kind, strings.Join(feedbackKinds, ", "))
	}
	if fi.Kind == "security" {
		return nil
	}
	if fi.Title == "" {
		if !tty {
			return errors.New("--title is required without a terminal")
		}
		if fi.Title = ask("Title: "); fi.Title == "" {
			return errors.New("a title is required")
		}
	}
	if tty && fi.Actual == "" {
		if fi.Kind == "bug" {
			fi.Actual = ask("What happened? ")
		} else {
			fi.Actual = ask("Details: ")
		}
	}
	if tty && fi.Kind == "bug" && fi.Expected == "" {
		fi.Expected = ask("What did you expect? ")
	}
	return nil
}

// draftIssue builds the scrubbed title and body.
func draftIssue(fi feedbackInput, b buildInfo, doctorReport string, s *scrubber) (title, body string) {
	var w strings.Builder
	fmt.Fprintf(&w, "**Kind:** %s\n\n", fi.Kind)
	orNA := func(v string) string { return cmpOr(strings.TrimSpace(v), "_not given_") }
	if fi.Kind == "bug" {
		fmt.Fprintf(&w, "### What happened\n\n%s\n\n### What I expected\n\n%s\n\n", orNA(fi.Actual), orNA(fi.Expected))
	} else {
		fmt.Fprintf(&w, "### Details\n\n%s\n\n", orNA(fi.Actual))
	}
	fmt.Fprintf(&w, "### Environment\n\n- sonarless-mcp %s", b.Version)
	if b.Commit != "" {
		fmt.Fprintf(&w, " (commit %s", b.Commit)
		if b.Date != "" {
			fmt.Fprintf(&w, ", %s", b.Date)
		}
		w.WriteString(")")
	}
	fmt.Fprintf(&w, "\n- %s/%s, %s\n\n", b.OS, b.Arch, b.Go)
	userPart := s.Scrub(w.String())
	report := s.ScrubReport(compactReport(doctorReport))
	return s.Scrub(fi.Title), userPart + "### `sonarless-mcp doctor --json`\n\n```json\n" + report + "\n```\n\n" +
		"<sub>Drafted by `sonarless-mcp feedback`; paths, user and host names, remote URLs and tokens were replaced by placeholders.</sub>\n"
}

// compactReport prints the doctor report with one check per line, so it
// stays readable and short enough for a prefilled issue URL more often.
func compactReport(raw string) string {
	var r struct {
		Schema  int               `json:"schema"`
		Version string            `json:"version"`
		OS      string            `json:"os"`
		Arch    string            `json:"arch"`
		Checks  []json.RawMessage `json:"checks"`
		Overall string            `json:"overall"`
	}
	if json.Unmarshal([]byte(raw), &r) != nil {
		return strings.TrimSpace(raw)
	}
	var b bytes.Buffer
	fmt.Fprintf(&b, `{"schema":%d,"version":%q,"os":%q,"arch":%q,"overall":%q,"checks":[`, r.Schema, r.Version, r.OS, r.Arch, r.Overall)
	for i, c := range r.Checks {
		var line bytes.Buffer
		_ = json.Compact(&line, c)
		b.WriteString("\n  " + line.String())
		if i < len(r.Checks)-1 {
			b.WriteString(",")
		}
	}
	b.WriteString("\n]}")
	return b.String()
}

// issueURL is the prefilled issues/new page.
func issueURL(title, body string) string {
	v := url.Values{"title": {title}}
	if body != "" {
		v.Set("body", body)
	}
	return issueRepoURL + "/issues/new?" + v.Encode()
}

// postIssue sends the issue with gh when it is installed and logged in, or
// through the browser.
func postIssue(ctx context.Context, out io.Writer, d *feedbackDeps, title, body string) error {
	if gh, err := d.look("gh"); err == nil {
		if _, err := d.run(ctx, "", gh, "auth", "status", "--hostname", "github.com"); err == nil {
			res, err := d.run(ctx, body, gh, "issue", "create", "-R", update.Repo, "--title", title, "--body-file", "-")
			if err == nil {
				fmt.Fprintf(out, "Sent: %s\n", strings.TrimSpace(lastLine(res)))
				return nil
			}
			fmt.Fprintf(out, "gh could not create the issue (%v); using the browser instead.\n", err)
		}
	}
	u := issueURL(title, body)
	if len(u) > maxIssueURL {
		if err := os.MkdirAll(d.saveDir, 0o700); err != nil {
			return err
		}
		file := filepath.Join(d.saveDir, "feedback-"+d.now().Format("20060102-150405")+".md")
		if err := os.WriteFile(file, []byte(body), 0o600); err != nil {
			return err
		}
		fmt.Fprintf(out, "The body is too long for a link. It is saved in\n  %s\nOpen this page and paste the file's contents as the description:\n  %s\n", file, issueURL(title, ""))
		return nil
	}
	if err := d.open(u); err != nil {
		fmt.Fprintf(out, "Open this page to post the issue:\n  %s\n", u)
		return nil
	}
	fmt.Fprintln(out, "Opened the prefilled issue in your browser; check it and press Submit there.")
	return nil
}

func lastLine(s string) string {
	lines := strings.Split(strings.TrimSpace(s), "\n")
	return lines[len(lines)-1]
}

// feedbackDraftText is the sonarless_feedback_draft tool's answer: the
// scrubbed draft and the command the user runs to send it. It sends nothing.
func feedbackDraftText(ctx context.Context, e *env, args map[string]any) (string, bool) {
	str := func(k string) string { v, _ := args[k].(string); return strings.TrimSpace(v) }
	fi := feedbackInput{Kind: cmpOr(str("kind"), "bug"), Title: str("title"), Actual: str("actual"), Expected: str("expected")}
	if fi.Kind == "security" {
		return "Security problems are never posted publicly. Give the user this link to report it privately: " + advisoryURL +
			" (see SECURITY.md). Do not draft a public issue for it.", false
	}
	if !slices.Contains(feedbackKinds, fi.Kind) || fi.Title == "" {
		return "Needs a title and a kind (bug, question or idea).", true
	}
	d := newFeedbackDeps(e)
	title, body := draftIssue(fi, d.build, d.doctor(ctx), d.scrub)
	cmd := []string{"sonarless-mcp", "feedback", "--kind", fi.Kind, "--title", shellQuote(d.scrub.Scrub(fi.Title))}
	if fi.Actual != "" {
		cmd = append(cmd, "--actual", shellQuote(d.scrub.Scrub(fi.Actual)))
	}
	if fi.Expected != "" {
		cmd = append(cmd, "--expected", shellQuote(d.scrub.Scrub(fi.Expected)))
	}
	return fmt.Sprintf("Draft issue for %s (scrubbed; nothing was sent):\n\nTitle: %s\n\n%s\n"+
		"Show it to the user: a host or remote name they typed is not recognized, so they check the text before sending. "+
		"Only with the user's yes: they run this in a terminal, which shows the same payload and asks before posting:\n  %s\n",
		issueRepoURL, title, body, strings.Join(cmd, " ")), false
}
