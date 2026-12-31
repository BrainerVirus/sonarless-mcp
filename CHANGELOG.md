# Changelog

All notable changes are generated from [Conventional Commits](https://www.conventionalcommits.org/) by semantic-release; GitHub Releases carry the same notes.

## [0.26.2](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.26.1...v0.26.2) (2026-12-31)

### Bug Fixes

* say in the downloads where the source of option-ext is ([#87](https://github.com/BrainerVirus/sonarless-mcp/issues/87)) ([cc4af2a](https://github.com/BrainerVirus/sonarless-mcp/commit/cc4af2aa4170331bfabb775b3101562e8f2a1d9b))

## [0.26.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.26.0...v0.26.1) (2026-12-24)

### Bug Fixes

* a cold start with a changed SonarQube version refreshes the saved texts ([#85](https://github.com/BrainerVirus/sonarless-mcp/issues/85)) ([723a6cf](https://github.com/BrainerVirus/sonarless-mcp/commit/723a6cfd341e20f93096834a775c24c2f73cece8))

## [0.26.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.25.1...v0.26.0) (2026-12-24)

### Features

* the tools of sonarqube-mcp 1.35, following each server's version ([#83](https://github.com/BrainerVirus/sonarless-mcp/issues/83)) ([c0ad8f5](https://github.com/BrainerVirus/sonarless-mcp/commit/c0ad8f58d0e8c8bee780fa1717ad232ef0bf7170))

## [0.25.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.25.0...v0.25.1) (2026-12-24)

### Bug Fixes

* **gateway:** every tool for clients that share one connection between projects ([#77](https://github.com/BrainerVirus/sonarless-mcp/issues/77)) ([717006b](https://github.com/BrainerVirus/sonarless-mcp/commit/717006be312ebe787cce0e03bc180ea1d0fda6c8))

## [0.25.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.24.1...v0.25.0) (2026-12-24)

### Features

* move sonarless-mcp from Go to Rust, upgraded in place ([#69](https://github.com/BrainerVirus/sonarless-mcp/issues/69)) ([99968f4](https://github.com/BrainerVirus/sonarless-mcp/commit/99968f40d016c8a66dc7ac64bed3a201e24d00de))

## [0.24.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.24.0...v0.24.1) (2026-12-11)

### Bug Fixes

* **remote:** never compare project keys longer than SonarQube allows ([#64](https://github.com/BrainerVirus/sonarless-mcp/issues/64)) ([bfcae13](https://github.com/BrainerVirus/sonarless-mcp/commit/bfcae13405d6d12370b141f8165a88edb86bb0c9))

## [0.24.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.23.2...v0.24.0) (2026-12-11)

### Features

* **agent:** sonarless_new_code tool, and where new code starts in sonarless_scan ([#61](https://github.com/BrainerVirus/sonarless-mcp/issues/61)) ([038e8d5](https://github.com/BrainerVirus/sonarless-mcp/commit/038e8d5426c1d63ce2ed8658a642db421dac5bdc)), closes [#60](https://github.com/BrainerVirus/sonarless-mcp/issues/60)

### Bug Fixes

* **feedback:** keep plain words after token: or password= out of the scrub ([#62](https://github.com/BrainerVirus/sonarless-mcp/issues/62)) ([52d9aa3](https://github.com/BrainerVirus/sonarless-mcp/commit/52d9aa347218895beaa89dd6ee237a48ca8ac45a)), closes [#60](https://github.com/BrainerVirus/sonarless-mcp/issues/60)

## [0.23.2](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.23.1...v0.23.2) (2026-12-11)

### Bug Fixes

* **scan:** give the cli scanner a work dir any host uid can create ([#59](https://github.com/BrainerVirus/sonarless-mcp/issues/59)) ([4ba2a8b](https://github.com/BrainerVirus/sonarless-mcp/commit/4ba2a8bec217cc9a1d413253e40dcfbb1cd931e5))

## [0.23.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.23.0...v0.23.1) (2026-12-11)

### Bug Fixes

* **update:** send a GitHub token and fall back to github.com when rate-limited ([#53](https://github.com/BrainerVirus/sonarless-mcp/issues/53)) ([77df6c8](https://github.com/BrainerVirus/sonarless-mcp/commit/77df6c859ee7b7fba9cf78ef926129c3ffb3b697))

## [0.23.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.22.0...v0.23.0) (2026-12-11)

### Features

* **mcp:** native engine by default; upgrade exit 1 without verifier; project port warning ([#51](https://github.com/BrainerVirus/sonarless-mcp/issues/51)) ([645af4c](https://github.com/BrainerVirus/sonarless-mcp/commit/645af4caffc66942c7a69ff722cb4e0b937e3952))

## [0.22.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.21.1...v0.22.0) (2026-12-10)

### Features

* **skill:** stop over docker, exact tool arguments, scan then query, remote --key ([#48](https://github.com/BrainerVirus/sonarless-mcp/issues/48)) ([612bd6a](https://github.com/BrainerVirus/sonarless-mcp/commit/612bd6abb4916fb2db5704964ad4bc588397c06a))

### Bug Fixes

* **idle:** a test binary never starts itself detached; it exits if started ([#47](https://github.com/BrainerVirus/sonarless-mcp/issues/47)) ([fed72f9](https://github.com/BrainerVirus/sonarless-mcp/commit/fed72f9e07609209aac8aaf2fd84141a5fd25d64))
* **mcp:** retry dropped read calls, wait for running scans, default keys at startup ([#42](https://github.com/BrainerVirus/sonarless-mcp/issues/42)) ([209b06c](https://github.com/BrainerVirus/sonarless-mcp/commit/209b06c8ed9f3dcfedf9c33bf4396339da8dfdc0))

## [0.21.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.21.0...v0.21.1) (2026-12-10)

### Performance Improvements

* **docs:** self-host the tour's font and polyfill; no third-party hosts ([#49](https://github.com/BrainerVirus/sonarless-mcp/issues/49)) ([e4994a9](https://github.com/BrainerVirus/sonarless-mcp/commit/e4994a9e448ec26592996b55a5f7d94219548cc1))

## [0.21.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.20.0...v0.21.0) (2026-12-10)

### Features

* **remote:** find a project's key on a remote, remote sync --key, scan sync hint ([#41](https://github.com/BrainerVirus/sonarless-mcp/issues/41)) ([e25aa07](https://github.com/BrainerVirus/sonarless-mcp/commit/e25aa0700c697e7dd177868a42e3ffcb075edeb5))
* **scan:** print a compact summary, save the full log; turn off scm when unusable ([#39](https://github.com/BrainerVirus/sonarless-mcp/issues/39)) ([de22c5e](https://github.com/BrainerVirus/sonarless-mcp/commit/de22c5e1425719c0e77397135d2bf47a5b0d7fe7))

### Bug Fixes

* **config:** validate typed settings; bad ports stop; ci lints the squash subject ([#44](https://github.com/BrainerVirus/sonarless-mcp/issues/44)) ([dd885fa](https://github.com/BrainerVirus/sonarless-mcp/commit/dd885fa87f0b7540dd8f9e6e41af949d4f451781)), closes [#n](https://github.com/BrainerVirus/sonarless-mcp/issues/n)
* **mcp:** normalize tool arguments to the schema and split mixed issue searches ([#40](https://github.com/BrainerVirus/sonarless-mcp/issues/40)) ([60b7436](https://github.com/BrainerVirus/sonarless-mcp/commit/60b74362f21f6416fe827d78ebffbb539aad5b24))
* **project:** use package.json's name only for JS/TS projects; read go.mod and others ([#43](https://github.com/BrainerVirus/sonarless-mcp/issues/43)) ([26f2b30](https://github.com/BrainerVirus/sonarless-mcp/commit/26f2b302d8ae2042cfc62a12f1340232b839f32b))

## [0.20.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.19.2...v0.20.0) (2026-12-10)

### Features

* **cli:** add doctor and feedback; agents get read-only MCP tools for both ([#38](https://github.com/BrainerVirus/sonarless-mcp/issues/38)) ([48ec228](https://github.com/BrainerVirus/sonarless-mcp/commit/48ec2282c520255c8c7adb537a502de864047fa2))

## [0.19.2](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.19.1...v0.19.2) (2026-12-10)

### Performance Improvements

* **update:** verify releases in an embedded helper; startup twice as fast ([#37](https://github.com/BrainerVirus/sonarless-mcp/issues/37)) ([be37340](https://github.com/BrainerVirus/sonarless-mcp/commit/be37340bcfdf57d946aa229f0b3176fa89bde2d9))

## [0.19.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.19.0...v0.19.1) (2026-12-10)

### Performance Improvements

* **update:** never make a command wait for a hanging release check ([#36](https://github.com/BrainerVirus/sonarless-mcp/issues/36)) ([6921d0c](https://github.com/BrainerVirus/sonarless-mcp/commit/6921d0c364d9fb79bb5db7b65e565bd8b1bccb2b))

## [0.19.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.18.0...v0.19.0) (2026-12-10)

### Features

* **clients:** register VS Code in Copilot's mcp-config.json; header-less clients pass a workspace ([#33](https://github.com/BrainerVirus/sonarless-mcp/issues/33)) ([4874386](https://github.com/BrainerVirus/sonarless-mcp/commit/48743864ae7bced31ddf05509a098e2307828220)), closes [#21](https://github.com/BrainerVirus/sonarless-mcp/issues/21)

## [0.18.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.17.0...v0.18.0) (2026-12-10)

### Features

* **config:** config set, unset and get edit settings from the command line ([#31](https://github.com/BrainerVirus/sonarless-mcp/issues/31)) ([85330ec](https://github.com/BrainerVirus/sonarless-mcp/commit/85330ec9ea9eaa318154955d9ee7d2327b2a15a3))

### Performance Improvements

* **server:** restart SonarQube from a JDK AOT cache it records itself ([#29](https://github.com/BrainerVirus/sonarless-mcp/issues/29)) ([f590357](https://github.com/BrainerVirus/sonarless-mcp/commit/f59035761679d1e6cf2dc00fdac7935230c76cf4))

## [0.17.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.16.0...v0.17.0) (2026-12-10)

### Features

* **clients:** support Grok Build (Cursor); skill copies in ~/.agents and ~/.claude only ([#22](https://github.com/BrainerVirus/sonarless-mcp/issues/22)) ([bda9b71](https://github.com/BrainerVirus/sonarless-mcp/commit/bda9b7176f5049ae83d8e3335eb29ea28f5eb6e9))
* **mcp:** opt-in native engine answers the SonarQube MCP tools in-process ([#28](https://github.com/BrainerVirus/sonarless-mcp/issues/28)) ([54ebc1b](https://github.com/BrainerVirus/sonarless-mcp/commit/54ebc1bc62c958865e7aac24516fd81c694b2ec3))
* **update:** refresh every installed skill copy on update, like ytrack upgrade ([#20](https://github.com/BrainerVirus/sonarless-mcp/issues/20)) ([b94226d](https://github.com/BrainerVirus/sonarless-mcp/commit/b94226df1e28183c9e1925eb9be4aa6939964bff)), closes [#19](https://github.com/BrainerVirus/sonarless-mcp/issues/19)

### Bug Fixes

* **deps:** go 1.27.5, SonarQube 26.12, scanner 12.5, bubbletea 2.3 and release tooling ([#23](https://github.com/BrainerVirus/sonarless-mcp/issues/23)) ([16d7d69](https://github.com/BrainerVirus/sonarless-mcp/commit/16d7d69d74779045ec432980b0c9b7556df5706e))
* **mcp:** default and alias projectKeys, the issue search's argument since MCP server 1.34 ([#25](https://github.com/BrainerVirus/sonarless-mcp/issues/25)) ([27c1983](https://github.com/BrainerVirus/sonarless-mcp/commit/27c1983fcd6b2cd70ab4e85272ee28b9e507f04d))

### Performance Improvements

* **scan:** keep the scanner's analyzers and JRE in a cache dir across scans ([#24](https://github.com/BrainerVirus/sonarless-mcp/issues/24)) ([7710a56](https://github.com/BrainerVirus/sonarless-mcp/commit/7710a565ed2dedbd38203ab3e6375fe832a7c13d)), closes [docs/performance.md#scanner-cache](https://github.com/docs/performance.md/issues/scanner-cache)

## [0.16.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.15.1...v0.16.0) (2026-11-25)

### Features

* **mcp:** start the MCP JVM from an AppCDS archive built in the background ([#18](https://github.com/BrainerVirus/sonarless-mcp/issues/18)) ([bc41b09](https://github.com/BrainerVirus/sonarless-mcp/commit/bc41b09079a7936b4f8ed790f6100d1266274ef6))

## [0.15.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.15.0...v0.15.1) (2026-11-25)

### Bug Fixes

* **docker:** drop anonymous volumes on removal; measured es heap, mcp memory, appcds ([#17](https://github.com/BrainerVirus/sonarless-mcp/issues/17)) ([aea58bb](https://github.com/BrainerVirus/sonarless-mcp/commit/aea58bb7b25bf7f28f9a22bdacf2ce205562268c))

## [0.15.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.14.0...v0.15.0) (2026-11-25)

### Features

* **mcp:** health-based readiness, leaner default toolsets, offline-remote fallback ([#16](https://github.com/BrainerVirus/sonarless-mcp/issues/16)) ([f8724ab](https://github.com/BrainerVirus/sonarless-mcp/commit/f8724ab3fdc3b92e484edb8b1a6ba4fa31c25167))

## [0.14.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.13.0...v0.14.0) (2026-11-25)

### Features

* **skill:** bench-measured skill fixes; the command tree moves to internal/cli ([#15](https://github.com/BrainerVirus/sonarless-mcp/issues/15)) ([6a759b2](https://github.com/BrainerVirus/sonarless-mcp/commit/6a759b2c5d030f81af3a3cfe16f20a74d21e0917))

## [0.13.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.12.0...v0.13.0) (2026-11-25)

### Features

* **scan:** opt-in --fail-on-gate exits 2 on a failing quality gate ([#14](https://github.com/BrainerVirus/sonarless-mcp/issues/14)) ([91d690f](https://github.com/BrainerVirus/sonarless-mcp/commit/91d690f61322e718f673bd77e063732220b88145))

## [0.12.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.11.0...v0.12.0) (2026-11-25)

### Features

* **mcp:** remote changes reach running gateway sessions on the next request ([#13](https://github.com/BrainerVirus/sonarless-mcp/issues/13)) ([55e4c08](https://github.com/BrainerVirus/sonarless-mcp/commit/55e4c0828839749f209f76cbdb6234f053990cfc))

## [0.11.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.10.0...v0.11.0) (2026-11-25)

### Features

* **cli:** every env var in --help, docs/ topic pages and a docs drift test ([#12](https://github.com/BrainerVirus/sonarless-mcp/issues/12)) ([4e0541e](https://github.com/BrainerVirus/sonarless-mcp/commit/4e0541ee1ef638af9208504e05a515ee74b625ed))

## [0.10.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.9.0...v0.10.0) (2026-11-25)

### Features

* **skill:** skill list, sync, install and uninstall, plus flag typo hints ([#11](https://github.com/BrainerVirus/sonarless-mcp/issues/11)) ([d2e629e](https://github.com/BrainerVirus/sonarless-mcp/commit/d2e629e73b5bf0e20e940b1bc821aa866a09c893))

## [0.9.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.8.1...v0.9.0) (2026-11-25)

### Features

* **upgrade:** signed, soaked self-upgrade with --check, --version, a version command and a notice ([#9](https://github.com/BrainerVirus/sonarless-mcp/issues/9)) ([bb0f984](https://github.com/BrainerVirus/sonarless-mcp/commit/bb0f984e75a261b08d02221c411c87a3acdeeea6))

## [0.8.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.8.0...v0.8.1) (2026-11-21)

### Bug Fixes

* **deps:** go 1.27.4, bubbletea v2, scanner 12.4 and release tooling on node 26 ([#8](https://github.com/BrainerVirus/sonarless-mcp/issues/8)) ([d8e04a3](https://github.com/BrainerVirus/sonarless-mcp/commit/d8e04a31843bc37315fddf95c2bdbba89d2f7ef9))

## [0.8.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.7.0...v0.8.0) (2026-11-21)

### Features

* **status:** memory, gateway sessions, bridges and scans; stop --all ([#7](https://github.com/BrainerVirus/sonarless-mcp/issues/7)) ([bfe6783](https://github.com/BrainerVirus/sonarless-mcp/commit/bfe6783ffdb9fde850ac020bb8421d37afd86397))

## [0.7.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.6.1...v0.7.0) (2026-11-21)

### Features

* **mcp:** one HTTP gateway per machine, clients connect directly instead of a shim each ([#6](https://github.com/BrainerVirus/sonarless-mcp/issues/6)) ([7b82fb0](https://github.com/BrainerVirus/sonarless-mcp/commit/7b82fb0783c338b4f3e9eb0a19934cb55d3b33ea))

## [0.6.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.6.0...v0.6.1) (2026-11-21)

### Performance Improvements

* **mcp:** lean JVM options for the shared MCP server, configurable ([#5](https://github.com/BrainerVirus/sonarless-mcp/issues/5)) ([5a2ce51](https://github.com/BrainerVirus/sonarless-mcp/commit/5a2ce5117c89347fca3a54bd6bee4ea978364fd1))

## [0.6.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.5.2...v0.6.0) (2026-11-21)

### Features

* **server:** smaller default SonarQube heaps, each configurable ([#4](https://github.com/BrainerVirus/sonarless-mcp/issues/4)) ([98c1a2d](https://github.com/BrainerVirus/sonarless-mcp/commit/98c1a2d6ee39e3816f653a0f266a94bf4a76349f))

## [0.5.2](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.5.1...v0.5.2) (2026-11-21)

### Bug Fixes

* **idle:** the daemon drops inherited descriptors and is reaped, not left defunct ([#3](https://github.com/BrainerVirus/sonarless-mcp/issues/3)) ([bf54430](https://github.com/BrainerVirus/sonarless-mcp/commit/bf54430785fdc36443459c8351a41224adf64169))

## [0.5.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.5.0...v0.5.1) (2026-10-05)

### Bug Fixes

* **clients:** keep symlinked configs and detect inline Codex entries ([8aaf0a6](https://github.com/BrainerVirus/sonarless-mcp/commit/8aaf0a6f7cea3e0f6f0f700f0085d8265885f1f4))
* **config:** handle BOMs and comments after quoted values ([1462a3e](https://github.com/BrainerVirus/sonarless-mcp/commit/1462a3e9ecf9659ff3e62cfd79c1ccb78f7f832e))
* **install:** Windows-safe updates, PATH via registry, no temp leaks ([ee72815](https://github.com/BrainerVirus/sonarless-mcp/commit/ee72815668489020a2b4a588a8d9def5efa3e07b))
* **mcp:** degrade instead of failing, and never leave a request unanswered ([d3db59f](https://github.com/BrainerVirus/sonarless-mcp/commit/d3db59fa2b5567e8f745f6eec344de28fcc20f30))
* **remote:** pick free ports and tell network errors from rejected tokens ([641a819](https://github.com/BrainerVirus/sonarless-mcp/commit/641a819cc4fd29d3fc8054df2a74984cb21f9b10))
* **scan:** keep files user-owned and explain busy ports ([356d1f7](https://github.com/BrainerVirus/sonarless-mcp/commit/356d1f7988b62957b787769a52ade513ae6c27ec))
* **sync:** apply what it can and report the rest ([534654c](https://github.com/BrainerVirus/sonarless-mcp/commit/534654c22f9c6558b53a85a0b452fd340126d18d))

## [0.5.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.4.0...v0.5.0) (2026-10-05)

### Features

* **agents:** expose sonarless tools over MCP and install an agent skill ([48b1c25](https://github.com/BrainerVirus/sonarless-mcp/commit/48b1c2502d541fc3238f4219e66a53fd140122fd))

## [0.4.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.6...v0.4.0) (2026-10-05)

### Features

* **remote:** sync a project's quality gate, rule sets and new code from a remote ([3add001](https://github.com/BrainerVirus/sonarless-mcp/commit/3add001e84c76547153c04b9dc50d4e48c2106c6))

## [0.3.6](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.5...v0.3.6) (2026-10-05)

### Bug Fixes

* **remote:** run remote MCP containers on the local container's exact image ([dfc8ac8](https://github.com/BrainerVirus/sonarless-mcp/commit/dfc8ac803b16be2f29379c10bd00936fd4552648))

## [0.3.5](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.4...v0.3.5) (2026-10-05)

### Bug Fixes

* **remote:** refuse analysis tokens with a clear explanation ([4bc5f13](https://github.com/BrainerVirus/sonarless-mcp/commit/4bc5f13857460157ec5605268d9540aabf8cda0c))

## [0.3.4](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.3...v0.3.4) (2026-10-05)

### Bug Fixes

* **install:** name the terminal and tailor the refresh hint for it ([eafa40d](https://github.com/BrainerVirus/sonarless-mcp/commit/eafa40d7b142386c329e8213085181000baeb1c8))

## [0.3.3](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.2...v0.3.3) (2026-10-05)

### Bug Fixes

* **install:** give the right refresh hint for the terminal in use ([df1ca38](https://github.com/BrainerVirus/sonarless-mcp/commit/df1ca3871773e1de18156e4b03a18da63555fc71))

## [0.3.2](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.1...v0.3.2) (2026-10-05)

### Bug Fixes

* **install:** set up PATH for every shell on the system ([057df1e](https://github.com/BrainerVirus/sonarless-mcp/commit/057df1e03834ef2184b2e07d7c532e3a3f197e1e))

## [0.3.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.3.0...v0.3.1) (2026-10-05)

### Bug Fixes

* **install:** put the binary on PATH and say how to refresh the shell ([38d2bc0](https://github.com/BrainerVirus/sonarless-mcp/commit/38d2bc0c72feb98312b3ab6b5deaa17fed24fa62))

## [0.3.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.2.1...v0.3.0) (2026-10-05)

### Features

* **install:** one cross-platform installer entry point ([1ae8eb9](https://github.com/BrainerVirus/sonarless-mcp/commit/1ae8eb95a40c9d89009aae36aa85c1853a25fcc4))
* **remote:** add `remote update` to change a remote's url, branch or token ([c6ffce2](https://github.com/BrainerVirus/sonarless-mcp/commit/c6ffce23574078bddce00a562571aec1ad269379))

## [0.2.1](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.2.0...v0.2.1) (2026-10-05)

### Bug Fixes

* **remote:** make the token prompt cancellable and validate tokens ([33326cc](https://github.com/BrainerVirus/sonarless-mcp/commit/33326ccddd72adf338bd7d87f69151caa09cab66))

## [0.2.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.1.0...v0.2.0) (2026-10-05)

### Features

* **remote:** query remote SonarQube servers next to the local one ([490a5a7](https://github.com/BrainerVirus/sonarless-mcp/commit/490a5a77ba6000dffefaa8a65a723feef109ee77))

## [0.1.0](https://github.com/BrainerVirus/sonarless-mcp/compare/v0.0.0...v0.1.0) (2026-10-05)

### Features

* **update:** self-update on start and refresh the shared MCP image ([592123c](https://github.com/BrainerVirus/sonarless-mcp/commit/592123cc4667d4b47acae8d294e38284148cdf79))

### Bug Fixes

* **setup:** never overwrite another sonarqube MCP server ([e1f4aa3](https://github.com/BrainerVirus/sonarless-mcp/commit/e1f4aa30acfde4d3490a6d709989c05167b2e180))
