# banane's Windows machine

banane's Windows CI (`.github/workflows/windows.yml`) runs on a Windows
Server 2022 machine of its own, which is also where Windows development
happens. It is a Lightsail instance, `banane-win`, in the Pomme AWS account
(ap-southeast-2: 8 GB of RAM, 2 vCPUs, 160 GB of disk).

## What's on it

`bootstrap.ps1` installs what GitHub's `windows-2022` image gives the
Windows jobs: Visual Studio 2022 Build Tools (C++ and the Windows SDK), Git
for Windows, PowerShell 7, LLVM 20, Python 3.11 (also as `python3`), Node LTS, Ruby, MSYS2
in `C:\msys64` with libcurl, and Rust in `C:\rust`, shared by everyone. Swift
6.4.3 installs per user: the bootstrap installs it for SYSTEM, and the
workflow installs it for the runner the first time it runs.

| Path | What |
| --- | --- |
| `C:\actions-runner` | The runner, as the `actions.runner.*` service, run by the local user `ghrunner`. Jobs work in `C:\actions-runner\_work`. |
| `C:\dev` | banane, cerise and conformance checkouts for development. CI never touches it. |
| `C:\bootstrap` | The setup scripts and their logs. |

## Reaching it

No ports are open to the internet except RDP, and that only from the
Lightsail console's browser client (Lightsail > banane-win > Connect).

The machine is a Systems Manager managed node, `mi-0ce0e11b693895577`.
Run PowerShell on it, as SYSTEM, with Run Command, from anywhere with AWS
credentials for the account:

```sh
aws ssm send-command --region ap-southeast-2 \
  --instance-ids mi-0ce0e11b693895577 \
  --document-name AWS-RunPowerShellScript \
  --parameters 'commands=["cd C:\\dev\\banane; git pull; cargo build 2>&1"]'
aws ssm get-command-invocation --region ap-southeast-2 \
  --instance-id mi-0ce0e11b693895577 --command-id <id>
```

Output over 24,000 characters is cut, so write long logs to a file and read
the end. Commands run one at a time; a long build holds the queue.

## Setting it up again

1. Create a Systems Manager hybrid activation for the `banane-win-ssm` role,
   and register the machine with `ssm-setup-cli.exe -register` (a Lightsail
   launch script can do it).
2. Run `bootstrap.ps1` as an administrator. It restarts the machine when it
   finishes.
3. Take a token from the repository's Settings > Actions > Runners > New
   self-hosted runner, and run `register-runner.ps1 -Token <token>`.

The runner carries the `banane-win` label. If the machine is down, set the
repository variable `BANANE_WINDOWS_RUNNER` to `github-hosted` and the
Windows jobs go back to GitHub's image. Pull requests from forks always use
GitHub's image, so code from outside the repository never runs here.

## Claude Code Remote Control

Claude Code runs on the machine as SYSTEM, under `claude-rc.py`, so Claude
sessions can work on it as one of the owner's Remote Control devices. A
scheduled task, `claude-rc`, runs `claude-rc.py serve` from `C:\dev\banane`
at boot. It answers Claude Code's first-run questions (enable Remote Control,
trust the folder) and restarts it if it stops; its output goes to
`C:\bootstrap\claude\remote-control.log`.

Signing in has to be the owner. `claude-rc.py login` writes the sign-in URL
to `C:\bootstrap\claude\login.log` and waits; the owner opens it, and the
code the page shows goes in `C:\bootstrap\claude\code.txt`. The login
expires after a while (`claude auth status --text` says when); sign in again
the same way.
