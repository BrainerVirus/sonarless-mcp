// Runs semantic-release's engine with the plugins of .releaserc.json. Its usual
// command line brings a copy of npm along, a third of all packages, to publish to a
// registry this project does not use; none of that has to sit next to the token and
// the signing identity.
//   node .github/scripts/release.mjs [--dry-run]
import release, { getLogger, resolveConfig, resolveEnvCi } from "@semantic-release/core";

const args = process.argv.slice(2);
const dryRun = args.includes("--dry-run");
if (args.some((arg) => arg !== "--dry-run")) {
  console.error("usage: node .github/scripts/release.mjs [--dry-run]");
  process.exit(1);
}

const { env, stdout, stderr } = process;
const cwd = process.cwd();
const context = { cwd, env, stdout, stderr, envCi: resolveEnvCi({ cwd, env }), logger: getLogger({ stdout, stderr }) };
if (!dryRun && (!context.envCi.isCi || context.envCi.isPr)) {
  console.error("Releases are made by release.yml on main; try --dry-run.");
  process.exit(1);
}

let configured;
try {
  configured = await resolveConfig(context, { dryRun }, { buildPlugins: true });
  const names = configured.options.plugins.map((plugin) => [plugin].flat()[0]);
  if (!names.includes("@semantic-release/github")) {
    throw new Error("No @semantic-release/github in .releaserc.json: this would tag a version and publish nothing.");
  }
} catch (error) {
  const tokens = [env.GITHUB_TOKEN, env.GH_TOKEN].filter(Boolean);
  console.error(tokens.reduce((text, token) => text.replaceAll(token, "[secure]"), error.message));
  process.exit(1);
}
context.options = configured.options;
try {
  await release({ context, plugins: configured.plugins });
} catch {
  process.exitCode = 1; // the engine has said why, without the token
}
