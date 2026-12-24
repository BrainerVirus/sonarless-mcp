# Remote SonarQube servers

Next to the local server you can add any number of remote ones, typically your
company's CI server, and ask the agent about either.

```sh
sonarless-mcp remote add work --url http://sonar.internal:9000 --branch develop   # token: hidden prompt
sonarless-mcp remote update work --token                      # new token (hidden prompt); keeps url/branch
sonarless-mcp remote update work --url http://10.0.0.5:9000   # server moved; keeps token
sonarless-mcp remote update work --branch main                # CI now analyzes main; keeps url/token
sonarless-mcp remote list                                     # name, whether it answers now, url, default branch
sonarless-mcp remote import work --branch develop             # reuse a SonarQube MCP entry another client already has
sonarless-mcp remote sync work                                # make local scans judge this project like CI
sonarless-mcp remote sync work --key com.acme:billing         # ...when CI knows the project under another key (saved)
sonarless-mcp remote remove work                              # the remote, its token and its MCP container
```

The token comes from a hidden prompt, from stdin with `--token-stdin`, or from
`SONARLESS_REMOTE_TOKEN`:

```sh
sonarless-mcp remote add work --url https://sonar.example.com --token-stdin < token.txt
```

Use a **User token** (`squ_…`, *My Account → Security*): analysis tokens
(`sqa_`, `sqp_`) can only submit scans, not read results, so they are refused.
A remote can be added while its server is unreachable; a new URL or token is
checked against the server when it answers, and saved with a warning when it
does not. A server that redirects where sonarless-mcp must not follow (from
`https` to `http`, in circles or to a broken address) is refused, and
`remote list` shows an already saved one as `bad redirect` with the reason:
correct the server's redirect or the remote's URL.

`remote import <name>` looks for a SonarQube MCP entry that is not
sonarless-mcp but has `SONARQUBE_URL` and `SONARQUBE_TOKEN` (such as a
Docker-based `sonarqube` server) and adds it as a remote. It reads VS Code's
user `mcp.json`, `~/.cursor/mcp.json` (Grok Build) and opencode's
`opencode.json` (in `~/.config/opencode` or `$XDG_CONFIG_HOME/opencode`), no
other client's file. The client entry is left as is.

## Asking about a remote

Every SonarQube tool then takes an optional `server` argument: `local` (default, your
working copy as last scanned) or a remote's name (what CI found, on the
remote's default branch). The workspace's project key and the remote's branch
are filled in.

No restart is needed after `remote add`, `update` or `remove` (or an edit of
`remotes.json`): the gateway and the stdio bridge notice the change on their
next request, so that request can already use the new remote. Calls already
running finish where they started. Clients that follow tool-list change
notifications refresh the `server` choices at once; others show them after
they reconnect to the MCP server (for example `/mcp` in Claude Code).

## Judge local scans like CI

```sh
sonarless-mcp remote sync work      # in the project
sonarless-mcp remote sync work ../other-project
```

`remote sync` copies the remote's quality gate, the quality profiles (rule
sets) the project uses there and its new-code definition to your local server,
and applies them to the project, so a local `scan` fails on the same conditions
CI would (for example 80% coverage, 3% duplication) before you push. Copies are
named `work: <name>`; nothing built in is changed, and built-in profiles that
are identical on both servers (same SonarQube version) are left as they are.
Run it again to pick up changes on the remote.

The sync time is recorded per project and remote (`remote-syncs.json` in the
cache dir). When a local `scan` fails its quality gate and the project was
never synced from a configured remote, or not in the last 30 days, `scan`
prints a hint on stderr naming `sonarless-mcp remote sync <name>` (never
synced remotes first, by name) and the other unsynced remotes, up to three in
all, then how many more; the agents' `sonarless_scan` adds the same hint to
its result. Without remotes, or
after a recent sync, it stays quiet.

## When the remote knows the project under another key

The project key comes from the workspace ([detection order](scanning.md#project-key-detection));
with nothing declared it is the directory name, while CI may have analyzed the
project as, say, `com.acme:billing`. sonarless-mcp then finds the project on
the remote in this order:

1. the key saved for this project and remote with `remote sync <name> --key <key>`;
2. the detected key itself;
3. the remote's projects (listed with `api/components/search`, at most 5,000;
   the list is kept for 5 minutes and shared by the lookups and hints of one
   process, so a burst of failing calls lists it once):
   a project is a **strong match** when its key, the last `:` segment of its
   key, or its name equals the detected key, its last segment or the
   directory name, ignoring case and everything but letters and digits, and
   that common form has at least 4 characters. `billing_service` matches
   `com.acme:billing-service`; `app` matches nothing strongly. Only when
   exactly **one** project matches strongly is it used, and then only to
   read: MCP tools on that server default to it and say so with their first
   result. When a call later fails because the remote no longer has that
   key (or the detected one), the session drops it and looks the project up
   once more; a key saved with `--key` is kept. The match is not saved, and
   `remote sync` never copies a gate or rule sets from it (a same-named
   project in another organization would match too): it applies nothing,
   prints the match and the command that confirms it, and exits 1:

   ```text
   work has no project "billing-service" (detected from directory name); its only close match "com.acme:billing-service" was not synced. If it is this project, confirm it with `sonarless-mcp remote sync work --key com.acme:billing-service` (saved for this project)
   ```

   `sonarless_remote_sync` returns the same as a tool error, so the agent
   asks you before passing `key`.

Otherwise nothing is guessed: `remote sync` fails and an MCP tool call that
fails on that server gets a note with the closest keys there (up to five, by
name similarity), for example:

```text
project "billing" is not on server "work"; closest keys there: com.acme:billing-ui, com.acme:billing-service
```

Pick the right one and save it:

```sh
sonarless-mcp remote sync work --key com.acme:billing-ui
```

The key must exist on the remote. The mapping lives in `remotes.json` under
the remote (`"projects": {"billing": "com.acme:billing-ui"}`, detected key to
remote key); running MCP sessions pick it up on their next request, and later
syncs need no `--key`. `--key` with the detected key itself removes the
mapping. Agents can do the same with `sonarless_remote_sync` and its `key`
argument. Local scans keep using the detected key; set
`SONARLESS_PROJECT_KEY` (or `sonar-project.properties`) instead if you want
the local project to carry CI's key too.

## Staying out of the way

- Nothing touches a remote unless a tool call asks for it: startup,
  `initialize` and the tool list use only the local server.
- Before a remote call, a 3-second reachability check (cached for 30 seconds)
  runs. If the server is down or you are off the VPN, the agent gets a clear
  tool error and keeps using the local server; the next call after you
  reconnect works.
- With the default native engine a remote needs no container. With
  `SONARLESS_MCP_ENGINE=java`, a remote's MCP container starts on its first
  successful use and stops with the rest when idle, so configured but unused
  remotes cost nothing.
- Settings live in `remotes.json` in the config dir; each token in its own
  private file, `remotes/<name>.token` (mode 0600), never in `remotes.json`.
