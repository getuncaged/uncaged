# Security Policy

Uncaged is a free, account-free, bring-your-own-model fork of the open-source Warp terminal. We appreciate the efforts of security researchers who help keep users of this fork safe.

## Reporting a Vulnerability

If you believe you've found a security vulnerability in Uncaged, please follow responsible disclosure practices and **do not** open a public GitHub issue or pull request, as this could expose the vulnerability before a fix is available.

Instead, please report it privately through GitHub:

- **GitHub Security Advisory (preferred):** [Open a private advisory](https://github.com/getuncaged/uncaged/security/advisories/new) on the Uncaged repository.

We will acknowledge your report and work with you to understand and resolve the issue as quickly as possible.

## Privacy & data handling

Uncaged has no accounts, no login, no telemetry, no analytics, no crash reporting and no cloud sync. It doesn't contact Warp's servers. Settings, history and Drive are stored on your machine. So are your model connections, which are in `~/.uncaged/`.

What leaves your machine depends on what you use. Besides the commands you run yourself, these features contact other services:

| Feature | What it contacts | When |
|---|---|---|
| **Agent Mode** | The model you connect in **Settings → Agents → Models**. It gets your conversation, context such as command output and file contents, and your API key if it needs one. A local model keeps this on your machine. | When you use the agent. Uncaged also asks the provider which models it has when you save or switch a connection, refresh the list, or open the model menu for the first time. It can ask again after a reply, to learn how much the model can take in |
| **CLI agents**, such as Claude Code | Whatever that agent is set up to use. Its own privacy settings apply. | When you use the agent |
| **MCP servers** | The servers you configure, and the sign-in service of those that need one. They get what the agent sends to their tools. | Servers in Uncaged's own MCP file start with the app and when you change that file. Servers you installed in Uncaged start again if they were running when you quit. Servers set up for other tools start by themselves only if you turn that on, and a project's servers only after you start them |
| **Git and GitHub features**, such as pull request details | Your Git host, through your own `git` and `gh` | When you work in a repository |
| **Gist sync** | GitHub, through `gh`. It uploads files from Uncaged's data folder to a secret gist in your account: themes, workflows and launch configurations, `notebooks` and `snippets` folders if you made them, and on macOS also settings and keybindings. Drive, with its notebooks and workflows, is left out, and so are model connections and their keys. | When you choose **Sync to gist** or **Restore from gist** |
| **SSH** | The host you connect to, through your own `ssh` | When you connect, and while you use that session |
| **Password managers** in environment variables | 1Password or LastPass, through their command-line tools | When you pick a secret, or load variables that use one |
| **Themes** | GitHub | When you browse, install or share themes |
| **Language servers** | nodejs.org, npm, GitHub or Go's module servers | When you install one |
| **Images in Markdown** | The site the image is on | When you open a file or notebook that shows an image from the web |
| **Update checks** | GitHub, described in the next section | Only after you turn them on |

A secret gist isn't listed publicly, but anyone who has its link can open it. Check your files for passwords before you sync.

## How updates are trusted (and what that does not cover)

Uncaged can check GitHub for a new release and install it. That is **off until
you turn it on** — the app makes no update request of any kind before you answer
the one-time prompt — and it can be turned off again in Settings, or disabled
outright with `UNCAGED_DISABLE_SELF_UPDATE=1`.

When it is on, this is the chain:

1. The release API is read over TLS from `api.github.com`. No identifier is
   sent; the only header that describes the client is a `User-Agent` of
   `Uncaged/<version>`, which does reveal the version you are running.
2. Each release asset comes with a SHA-256 **digest published in that API
   response**, separately from the file it describes.
3. The download is fetched over HTTPS from a GitHub host — the URL and every
   redirect hop are checked, because the URL arrives in the API response and is
   therefore untrusted input.
4. The downloaded file is hashed **from disk** and compared to the digest before
   the disk image is mounted or anything is installed. A mismatch deletes the
   file and aborts.

**What this does not prove.** The digest is computed by GitHub over what GitHub
stores. It shows the bytes you received are the bytes GitHub has — nothing more.
It does not establish who published them. Uncaged is ad-hoc signed: it has no
Apple Developer ID and no notarization, so there is no independent signature to
check, and macOS performs no Gatekeeper assessment on a bundle the app installs
itself.

So **publish access to this repository is the security perimeter of the
updater.** Anyone who could push a release could publish a malicious build and a
matching digest, over valid TLS, and consenting clients would install it. We
would rather say that plainly than let a checksum imply a guarantee it does not
give.

Mitigations we consider on the roadmap, in order: an offline signature over a
release manifest, using a key that never touches CI; GitHub artifact
attestations; and a Developer ID with notarization, which would also let macOS
form its own opinion.

If you would rather not rely on that chain, install and update through Homebrew
or winget — both verify their own checksums, and the app deliberately refuses to
self-update an install a package manager owns.
