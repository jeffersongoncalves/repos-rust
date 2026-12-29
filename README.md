![repos-rust](banners/repos-rust.png)

# repos-rust

A multi-host bulk git repository manager. Clone, pull, list open issues and audit hundreds of repos on GitHub, GitLab and Bitbucket from one terminal, with one native `repos` binary.

```console
> repos pull ~/code/acme
  acme/widgets ........................................... 812.40ms DONE
  acme/gadgets ........................................... 640.11ms DONE

  INFO  2 repos processed, 0 failed.
```

It replaces [repos-cli](https://github.com/jeffersongoncalves/repos-cli), the PHP version: same command, same options, same saved credentials, no runtime to install.

## Install

**Scoop**

```console
scoop bucket add repos-rust https://github.com/jeffersongoncalves/repos-rust
scoop install repos-rust
```

**winget**

```console
winget install JeffersonGoncalves.ReposRust
```

**Cargo**

```console
cargo install jeffersongoncalves-repos-rust
```

**Download**: grab the archive for your machine from [Releases](https://github.com/jeffersongoncalves/repos-rust/releases) (`x86_64-pc-windows-msvc` for most PCs, `aarch64-pc-windows-msvc` for ARM) and put `repos.exe` in a folder on your `PATH`. Linux (static musl) and macOS builds are there too.

Coming from repos-cli? Run `composer global remove jeffersongoncalves/repos-cli` first so the two `repos` commands don't clash. Your saved logins keep working.

`git` must be on your `PATH` for `clone` and `pull`.

## Usage

### Authenticate

Clones use your local SSH key, same as any `git clone`. The saved token is only used for API calls (listing repos, issues, audits): one login per host you use.

```console
repos auth:github:login --device     # GitHub device flow: open the URL, enter the code
repos auth:github:login              # or paste a classic token with the `repo` scope
repos auth:gitlab:login --device     # GitLab device flow
repos auth:gitlab:login              # or a personal access token with `read_api`
repos auth:bitbucket:login           # Atlassian account email + API token
repos auth:show                      # every host and profile
repos auth:show --verify             # ping each host to check the saved credential
```

Device-flow tokens refresh themselves once they expire. Bitbucket has no device flow: create an [API token](https://support.atlassian.com/bitbucket-cloud/docs/api-tokens/) with Read on User (`read:user:bitbucket`), Repositories (`read:repository:bitbucket`) and Issues (`read:issue:bitbucket`).

Every `auth:*:login` takes `--profile=<name>` (default `default`) to keep several credentials per host side by side; `clone`, `issues` and `audit` take `--profile=` to pick one.

Credentials are stored in `~/.repos-cli/config.json` (`HOME`, then `USERPROFILE`), the same file the PHP version used, with `0600` permissions on Linux and macOS. Prompts read from the terminal (hidden) or from stdin; `-n` makes them fail instead.

### Clone

```console
repos clone git@github.com:acme/widgets.git      # single repo by URL
repos clone acme/widgets --host=github           # single repo by owner/repo
repos clone acme --host=github --path=~/code/acme   # every repo of an owner/org
```

Bulk clones pull the repos that are already cloned, so re-running it is how you update everything. Submodules are cloned recursively (`git clone --recurse-submodules`).

### Pull

```console
repos pull ~/code/acme    # git pull --all --recurse-submodules in every repo one level under the folder
```

Exits `1` when any pull fails.

### Issues

```console
repos issues acme/widgets --host=github   # one repo
repos issues acme --host=github           # every repo of an owner/org (GitHub: one search, --qualifier=org|user)
```

### Audit (GitHub)

Hygiene report for every repo of an owner; run it from the folder that holds your clones:

```console
repos audit acme --automerge-template=~/templates/dependabot-auto-merge.yml
repos audit acme --only=ci,dependabot-prs        # just the red builds
repos audit acme --only=catalog --catalog=plugins.json --catalog-ignore=acme/website
repos audit acme --only=changelog --changelog-updater-sha=f7c43fed0c8760b25199be6eae5c28fc22830ec6
repos audit acme --skip=clone --filter=filament --exclude=legacy-app,old-site
repos audit acme --json > audit.json             # pure JSON, no progress bar
```

| Check | Flags a repo when |
|-------|-------------------|
| `clone` | there's no clone of it under `--path` (default: current directory) |
| `website` | its website points to packagist.org |
| `description` | the description is empty |
| `branch` | the default branch isn't the highest `N.x` branch (multi-branch packages) or `main` |
| `dependabot` | `.github/dependabot.yml` is missing |
| `automerge` | `dependabot-auto-merge.yml` differs from `--automerge-template` (skipped without it) |
| `ci` | a push-triggered workflow run of the default branch's HEAD commit failed |
| `immutable` | release immutability is disabled (skipped when the token can't read the setting) |
| `tests` | a PHP repo has no `tests/` folder or no workflow whose file name contains `test` |
| `migrations` | a `database/migrations/*.php.stub` isn't registered in `src/*ServiceProvider.php` (skipped with `discoversMigrations()`) |
| `pinned` | `composer.json` requires a package at an exact version instead of a range |
| `compat` | the README compatibility table doesn't list every `N.x` branch with the Filament major it requires |
| `dependabot-ignore` | an `N.x` composer entry in `dependabot.yml` doesn't ignore the next Filament major |
| `kit-drift` | a starter kit's shared infra files differ from its FilaKit base (`filakit`, `filakitv4`, `filakitv5`) |
| `stale-own` | a starter kit's `composer.lock` locks one of the owner's packages below its newest release of the same major |
| `own-major` | `composer.json` requires one of the owner's Filament-agnostic packages below its newest major |
| `changelog` | `update-changelog.yml` pins `stefanzweifel/changelog-updater-action` to another commit than `--changelog-updater-sha`, or a floating ref (skipped without it) |
| `assets` | the repo commits `public/vendor/livewire` without `.github/workflows/assets.yml` |
| `dependabot-prs` | an open Dependabot pull request has failing checks |
| `social` | a public repo still uses GitHub's generated social preview |
| `catalog` | a `--catalog` entry has no GitHub repo, an archived one or no Packagist package; or the owner publishes a package the catalog doesn't list (skipped without it) |

Network errors and GitHub 5xx are retried; a repo that still can't be read is reported as an `error` finding and the audit moves on. Archived repos and forks are skipped unless you pass `--include-archived` / `--include-forks`.

## Exit codes

| Code | Meaning |
|------|---------|
| `0` | success (`audit`: no findings) |
| `1` | an error, a failed pull, or `audit` findings |

Colours follow the terminal; `NO_COLOR` or `--no-ansi` turns them off. Commands can be abbreviated (`repos a:sh`).

## License

MIT. See [LICENSE.md](LICENSE.md).
