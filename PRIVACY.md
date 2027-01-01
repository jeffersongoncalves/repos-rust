# Privacy Policy

Last updated: January 1, 2027

This policy covers repos-rust (the `repos` command), a command-line tool to manage many git repositories published by Jefferson Gonçalves at <https://github.com/jeffersongoncalves/repos-rust>.

**In short:** `repos` runs on your computer and talks to the git hosts you use. It has no server of its own, no telemetry, no analytics and no ads. The developer does not receive your data.

## What is stored on your computer

| Data | Where |
|------|-------|
| GitHub and GitLab: your access token and, for a device login, its refresh token and expiry time | The config file |
| Bitbucket: your Atlassian account email and API token | The config file |
| Names of your saved profiles | The config file |
| Repositories you clone or pull | The folder you choose |

The config file is `%USERPROFILE%\.repos-cli\config.json` on Windows, `~/.repos-cli/config.json` on macOS and Linux.

**It is plain text, not encrypted.** On macOS and Linux its permissions let only your user read it. On Windows it has the permissions of your user folder. Anyone who can read it can use the saved login.

## What is sent, and to whom

All connections use HTTPS, unless you configure a different address yourself.

- **GitHub** (`github.com`, `api.github.com`), **GitLab** (`gitlab.com`) and **Bitbucket** (`api.bitbucket.org`), only the hosts you use: your sign-in, and requests to list repositories and issues or audit repository settings. These requests carry your token for that host.
- **Packagist** (`packagist.org`, `repo.packagist.org`), only when `repos audit` needs package data: the vendor and package names. No token is sent.
- **GitHub**, only when you run `repos self-update`: a request for the latest release, and its download.

As with any connection, each service also sees your IP address. These services handle the data under their own policies: [GitHub](https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement), [GitLab](https://about.gitlab.com/privacy/), [Atlassian](https://www.atlassian.com/legal/privacy-policy) and [Packagist](https://packagist.org/about).

Cloning and pulling run your local `git`, with your own SSH keys. `repos` does not read or store those keys.

`repos` does not send your data to the developer, and the developer does not sell or share it.

## How to delete your data

- **Saved logins:** delete the `.repos-cli` folder in your home folder.
- **Cloned repositories:** delete their folders yourself.

Uninstalling `repos` does not delete the config file. Deleting the saved logins does not cancel them at each host. To do that, revoke the token or the authorized app in your GitHub, GitLab or Atlassian account settings.

Data stays on your computer until you delete it.

## Changes and contact

Changes to this policy are published in this file, and its history is public in the repository. For privacy questions, write to the contact address in the [security policy](https://github.com/jeffersongoncalves/fleet/blob/main/.github/SECURITY.md).
