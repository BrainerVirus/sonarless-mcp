package cli

import (
	"context"
	"fmt"
	"html"
	"io/fs"
	"os"
	"path/filepath"
	"regexp"
	"slices"
	"strings"
	"testing"

	"github.com/spf13/cobra"
	"github.com/spf13/pflag"
)

// repoRoot is the module root, two levels above this package.
const repoRoot = "../.."

// Every SONARLESS_* variable the code reads must be in `sonarless-mcp --help`.
func TestRootHelpListsEveryEnvVar(t *testing.T) {
	help := newRootCommand(context.Background()).Long
	literal := regexp.MustCompile(`"(SONARLESS_[A-Z0-9_]+)"`)
	found := map[string]bool{}
	for _, dir := range []string{"cmd", "internal"} {
		err := filepath.WalkDir(filepath.Join(repoRoot, dir), func(p string, d fs.DirEntry, err error) error {
			if err != nil || d.IsDir() || !strings.HasSuffix(p, ".go") || strings.HasSuffix(p, "_test.go") {
				return err
			}
			b, err := os.ReadFile(p)
			if err != nil {
				return err
			}
			for _, m := range literal.FindAllStringSubmatch(string(b), -1) {
				found[m[1]] = true
			}
			return nil
		})
		if err != nil {
			t.Fatal(err)
		}
	}
	if len(found) < 25 {
		t.Fatalf("found only %d SONARLESS_* variables in the source; the scanner is broken", len(found))
	}
	for name := range found {
		if !regexp.MustCompile(`(?m)^  ` + name + `$`).MatchString(help) {
			t.Errorf("sonarless-mcp --help does not list %s", name)
		}
	}
}

// docFiles are the markdown and HTML files whose command lines must match
// the CLI.
func docFiles(t *testing.T) []string {
	t.Helper()
	files := []string{"README.md", "AGENTS.md", "CONTRIBUTING.md", "SECURITY.md"}
	for _, dir := range []string{"docs", filepath.Join("internal", "clients", "skill")} {
		_ = filepath.WalkDir(filepath.Join(repoRoot, dir), func(p string, d fs.DirEntry, err error) error {
			if err == nil && !d.IsDir() && (strings.HasSuffix(p, ".md") || strings.HasSuffix(p, ".html")) {
				rel, _ := filepath.Rel(repoRoot, p)
				files = append(files, rel)
			}
			return nil
		})
	}
	return files
}

// Every `sonarless-mcp …` command line in the README, docs/ (the HTML tour
// included) and the agent skill must name real commands and flags: a renamed or removed one fails
// here, with the file and line, not in a user's terminal.
func TestDocsNameOnlyRealCommandsAndFlags(t *testing.T) {
	checked := 0
	for _, f := range docFiles(t) {
		b, err := os.ReadFile(filepath.Join(repoRoot, f))
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			t.Fatal(err)
		}
		drift := docDrift
		if strings.HasSuffix(f, ".html") {
			drift = htmlDrift
		}
		n, problems := drift(filepath.ToSlash(f), string(b))
		checked += n
		for _, p := range problems {
			t.Error(p)
		}
	}
	if checked < 60 {
		t.Errorf("found only %d sonarless-mcp command lines in the docs; the scanner is broken", checked)
	}
}

func TestDocDriftReportsFileAndLine(t *testing.T) {
	for text, want := range map[string]string{
		"# x\n\n```sh\nsonarless-mcp scan --tets\n```\n":                     `x.md:4: sonarless-mcp scan --tets: unknown flag: --tets`,
		"# x\r\n\r\n```sh\r\nsonarless-mcp scan --tets\r\n```\r\n":           `x.md:4: sonarless-mcp scan --tets: unknown flag: --tets`,
		"one\ntwo `sonarless-mcp remote lst` three\n":                        `x.md:2: sonarless-mcp remote lst: unknown command "lst" for "sonarless-mcp remote"`,
		"```\nok\n```\n\nRun `sonarless-mcp stats`.\n":                       `x.md:5: sonarless-mcp stats: unknown command "stats" for "sonarless-mcp"`,
		"Use `--no-such-flag`.\n":                                            `x.md:1: --no-such-flag is not a flag of any sonarless-mcp command`,
		"```sh\nsonarless-mcp skill install --dir x --jsn  # comment\n```\n": `x.md:2: sonarless-mcp skill install --dir x --jsn: unknown flag: --jsn`,
		// `config [dir]` takes an optional dir, so a made-up subcommand must
		// not pass as one.
		"```sh\n\nsonarless-mcp config frob SONARLESS_X 1\n```\n": `x.md:3: sonarless-mcp config frob SONARLESS_X 1: unknown command "frob" for "sonarless-mcp config"`,
		"Run `sonarless-mcp config frob`.\n":                      `x.md:1: sonarless-mcp config frob: unknown command "frob" for "sonarless-mcp config"`,
		// Positional arguments go through the command's own Args check.
		"`sonarless-mcp status now`\n":             `x.md:1: sonarless-mcp status now: unknown command "now" for "sonarless-mcp status"`,
		"`sonarless-mcp config get A B`\n":         `x.md:1: sonarless-mcp config get A B: accepts 1 arg(s), received 2`,
		"`sonarless-mcp remote remove <name> x`\n": `x.md:1: sonarless-mcp remote remove <name> x: accepts 1 arg(s), received 2`,
	} {
		t.Run(want, func(t *testing.T) {
			_, problems := docDrift("x.md", text)
			if len(problems) != 1 || problems[0] != want {
				t.Errorf("problems = %q, want [%q]", problems, want)
			}
		})
	}
	t.Run("placeholders, comments, other commands and real flags pass", func(t *testing.T) {
		text := "```sh\n" +
			"sonarless-mcp remote add <name> --url <url> [--branch <branch>]   # --bogus in a comment\n" +
			"sonarless-mcp scan -D sonar.exclusions=**/gen/** --tests\n" +
			"sonarless-mcp remote add work --url https://sonar.example.test --token-stdin < token.txt\n" +
			"cosign verify-blob --bundle checksums.txt.sigstore.json checksums.txt\n" +
			"```\n" +
			"`sonarless-mcp <command> --help`, `sonarless-mcp status [--json]`, `--allow-unsigned`, " +
			"`claude mcp add -s user sonarqube -- /bin/sonarless-mcp mcp`, `sonarless-mcp remote list|remove <name>`\n" +
			"`sonarless-mcp config ./web`, `sonarless-mcp config <dir>`, `sonarless-mcp config ~/src/app`, " +
			"`sonarless-mcp config set --project SONARLESS_PROJECT_KEY acme_web`, `sonarless-mcp scan …`\n"
		if n, problems := docDrift("x.md", text); n != 11 || len(problems) != 0 {
			t.Errorf("command lines %d, problems %q", n, problems)
		}
	})
}

// The HTML tour quotes commands in <code> and <pre>; they are checked like
// markdown code, and prose, comments and scripts are not.
func TestHTMLDriftReportsFileAndLine(t *testing.T) {
	text := "<!doctype html>\n" +
		"<p>Run <code>sonarless-mcp setup</code> first; sonarless-mcp stats in prose is not checked.</p>\n" +
		"<p><code>sonarless-mcp <span class=\"k\">stats</span></code> and <code>--no-such-flag</code></p>\n" +
		"<!-- <code>sonarless-mcp frob</code> -->\n" +
		"<script>const s = \"<code>sonarless-mcp frob</code>\";</script>\n" +
		"<pre class=\"sh\"><code>$ sonarless-mcp scan --tests\n" +
		"sonarless-mcp scan --tets<br>sonarless-mcp remote add &lt;name&gt; --url &lt;url&gt;\n" +
		"</code></pre>\n" +
		"<p>Then <code>sonarless-mcp\n  remote lst</code>.</p>\n" +
		"<P><CODE>sonarless-mcp status --json &amp;&amp; echo ok</CODE></P>\n"
	n, problems := htmlDrift("x.html", text)
	want := []string{
		`x.html:3: sonarless-mcp stats: unknown command "stats" for "sonarless-mcp"`,
		`x.html:3: --no-such-flag is not a flag of any sonarless-mcp command`,
		`x.html:7: sonarless-mcp scan --tets: unknown flag: --tets`,
		`x.html:9: sonarless-mcp remote lst: unknown command "lst" for "sonarless-mcp remote"`,
	}
	if n != 7 || !slices.Equal(problems, want) {
		t.Errorf("command lines %d, problems:\n%s\nwant 7 and:\n%s", n, strings.Join(problems, "\n"), strings.Join(want, "\n"))
	}
}

var (
	fenceLine  = regexp.MustCompile("^\\s*```")
	inlineCode = regexp.MustCompile("`([^`\n]+)`")
	flagWord   = regexp.MustCompile(`^(--[a-z][a-z0-9-]*|-[A-Za-z])(=.*)?$`)
)

// docDrift checks every sonarless-mcp command line in a markdown text's
// fenced blocks and inline code spans against the real command tree. It
// returns how many command lines it checked and one "file:line: …" problem
// per unknown command or flag.
func docDrift(file, text string) (int, []string) {
	text = strings.ReplaceAll(text, "\r\n", "\n")
	checked := 0
	var problems []string
	inFence := false
	for i, line := range strings.Split(text, "\n") {
		if fenceLine.MatchString(line) {
			inFence = !inFence
			continue
		}
		var snippets []string
		if inFence {
			snippets = []string{line}
		} else {
			for _, m := range inlineCode.FindAllStringSubmatch(line, -1) {
				snippets = append(snippets, m[1])
			}
		}
		for _, s := range snippets {
			c, problem := checkSnippet(file, i+1, s, inFence)
			checked += c
			if problem != "" {
				problems = append(problems, problem)
			}
		}
	}
	return checked, problems
}

// checkSnippet checks one line of code, from a block (inBlock) or an inline
// span, at file:line. It returns 1 when the snippet runs sonarless-mcp, and
// a "file:line: …" problem for an unknown command or flag.
func checkSnippet(file string, line int, s string, inBlock bool) (int, string) {
	words := shellWords(s)
	start := commandStart(words)
	if start < 0 {
		// A flag named on its own in an inline span must exist on some
		// command.
		if !inBlock && len(words) == 1 {
			if m := flagWord.FindStringSubmatch(words[0]); m != nil && !anyCommandHas(newRootCommand(context.Background()), m[1]) {
				return 0, fmt.Sprintf("%s:%d: %s is not a flag of any sonarless-mcp command", file, line, m[1])
			}
		}
		return 0, ""
	}
	if err := checkCommandLine(words[start+1:]); err != nil {
		msg, _, _ := strings.Cut(err.Error(), "\n") // drop cobra's suggestions
		return 1, fmt.Sprintf("%s:%d: %s: %s", file, line, strings.Join(words[start:], " "), msg)
	}
	return 1, ""
}

var (
	// htmlSkipped are the parts of an HTML page that are not shown text.
	htmlSkipped = regexp.MustCompile(`(?is)<!--.*?-->|<script\b.*?</script\s*>|<style\b.*?</style\s*>`)
	htmlPre     = regexp.MustCompile(`(?is)<pre\b[^>]*>(.*?)</pre\s*>`)
	htmlCode    = regexp.MustCompile(`(?is)<code\b[^>]*>(.*?)</code\s*>`)
	htmlBreak   = regexp.MustCompile(`(?i)\n|<br\s*/?>`)
	htmlTag     = regexp.MustCompile(`(?s)<[^>]*>`)
)

// htmlText is the shown text of an HTML fragment: tags dropped, entities
// decoded.
func htmlText(fragment string) string {
	return html.UnescapeString(htmlTag.ReplaceAllString(fragment, ""))
}

// htmlDrift is docDrift for an HTML page: each line of a <pre> block (split
// at newlines and <br>) is checked like a fenced line, and each <code>
// element outside one like an inline span, with its whitespace collapsed.
// Prose, comments, scripts and styles are not checked.
func htmlDrift(file, text string) (int, []string) {
	text = strings.ReplaceAll(text, "\r\n", "\n")
	// Blank out what must not be read, keeping offsets and so line numbers.
	blank := func(s string) string {
		return strings.Map(func(r rune) rune {
			if r == '\n' {
				return r
			}
			return ' '
		}, s)
	}
	text = htmlSkipped.ReplaceAllStringFunc(text, blank)
	lineAt := func(offset int) int { return strings.Count(text[:offset], "\n") + 1 }
	checked := 0
	type found struct {
		line    int
		problem string
	}
	var all []found
	check := func(line int, s string, inBlock bool) {
		c, problem := checkSnippet(file, line, s, inBlock)
		checked += c
		if problem != "" {
			all = append(all, found{line, problem})
		}
	}
	for _, m := range htmlPre.FindAllStringSubmatchIndex(text, -1) {
		inner, at := text[m[2]:m[3]], m[2]
		for _, seg := range htmlBreak.FindAllStringIndex(inner+"\n", -1) {
			check(lineAt(at), htmlText(inner[at-m[2]:seg[0]]), true)
			at = m[2] + seg[1]
		}
	}
	text = htmlPre.ReplaceAllStringFunc(text, blank)
	for _, m := range htmlCode.FindAllStringSubmatchIndex(text, -1) {
		check(lineAt(m[2]), strings.Join(strings.Fields(htmlText(text[m[2]:m[3]])), " "), false)
	}
	// <pre> blocks were read first: report in page order.
	slices.SortStableFunc(all, func(a, b found) int { return a.line - b.line })
	var problems []string
	for _, f := range all {
		problems = append(problems, f.problem)
	}
	return checked, problems
}

// checkCommandLine resolves args against a fresh command tree with Find and
// parses the rest with the resolved command's flags. A <placeholder> in a
// command position ends the resolution.
func checkCommandLine(args []string) error {
	root := newRootCommand(context.Background())
	root.InitDefaultHelpCmd()
	root.InitDefaultCompletionCmd()
	cmdArgs := args
	if i := slices.IndexFunc(args, isPlaceholder); i >= 0 {
		cmdArgs = args[:i]
	}
	cmd, rest, err := root.Find(cmdArgs)
	if err != nil {
		return err
	}
	rest = append(rest, args[len(cmdArgs):]...)
	if cmd.HasSubCommands() && !cmd.Runnable() {
		for _, w := range rest {
			if strings.HasPrefix(w, "-") {
				continue
			}
			if !isPlaceholder(w) {
				return fmt.Errorf("unknown command %q for %q", w, cmd.CommandPath())
			}
			break
		}
	}
	cmd.InitDefaultHelpFlag()
	cmd.InitDefaultVersionFlag()
	if err := cmd.ParseFlags(rest); err != nil {
		return err
	}
	positional := cmd.Flags().Args()
	// A command with subcommands and an optional argument, such as
	// `config [dir]`, would take a made-up subcommand as that argument: one
	// that is not a placeholder or a path is an unknown command.
	if cmd.HasSubCommands() && len(positional) > 0 && !isPlaceholder(positional[0]) && !pathLike(positional[0]) {
		return fmt.Errorf("unknown command %q for %q", positional[0], cmd.CommandPath())
	}
	// "…" stands for any number of arguments, so it ends the count.
	if slices.ContainsFunc(positional, isEllipsis) || cmd.Args == nil {
		return nil
	}
	return cmd.ValidateArgs(positional)
}

func isEllipsis(w string) bool { return w == "…" || w == "..." }

// pathLike reports whether a word reads as a path: ".", "..", or one with a
// separator, a leading "~" or "$" (a variable).
func pathLike(w string) bool {
	return w == "." || w == ".." || strings.ContainsAny(w, `/\`) || strings.HasPrefix(w, "~") || strings.HasPrefix(w, "$")
}

var envAssign = regexp.MustCompile(`^[A-Z_][A-Z0-9_]*=`)

// commandStart is the index of "sonarless-mcp" when a line runs it: first,
// after a "$" prompt or after VAR=value assignments; -1 otherwise.
func commandStart(words []string) int {
	for i, w := range words {
		switch {
		case w == "sonarless-mcp":
			return i
		case w == "$" || envAssign.MatchString(w):
		default:
			return -1
		}
	}
	return -1
}

func isPlaceholder(w string) bool { return strings.HasPrefix(w, "<") || isEllipsis(w) }

func anyCommandHas(cmd *cobra.Command, flag string) bool {
	cmd.InitDefaultHelpFlag()
	cmd.InitDefaultVersionFlag()
	for _, set := range []*pflag.FlagSet{cmd.Flags(), cmd.PersistentFlags()} {
		if name, ok := strings.CutPrefix(flag, "--"); ok {
			if set.Lookup(name) != nil {
				return true
			}
		} else if set.ShorthandLookup(flag[1:]) != nil {
			return true
		}
	}
	return slices.ContainsFunc(cmd.Commands(), func(c *cobra.Command) bool { return anyCommandHas(c, flag) })
}

// shellWords splits a command line into words as a POSIX shell would for
// quoting, drops the [ ] around optional parts and the backticks around
// inline commands in program output, and stops at a comment, pipe, list
// operator or redirection (a lone "<" included).
func shellWords(line string) []string {
	var words []string
	var cur strings.Builder
	inWord := false
	var quote rune
	flush := func() {
		if inWord {
			if w := strings.Trim(cur.String(), "[]`"); w != "" {
				words = append(words, w)
			}
			cur.Reset()
			inWord = false
		}
	}
	for _, r := range line {
		switch {
		case quote != 0:
			if r == quote {
				quote = 0
			} else {
				cur.WriteRune(r)
			}
		case r == '\'' || r == '"':
			quote, inWord = r, true
		case r == ' ' || r == '\t':
			if cur.String() == "<" { // an input redirection, not a <placeholder>
				return words
			}
			flush()
		case r == '|' || r == ';' || r == '&' || r == '(' || (!inWord && (r == '#' || r == '>')):
			flush()
			return words
		default:
			cur.WriteRune(r)
			inWord = true
		}
	}
	flush()
	return words
}
