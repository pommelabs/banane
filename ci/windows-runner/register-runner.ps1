# Registers the machine set up by bootstrap.ps1 as a self-hosted runner for
# pommelabs/banane and starts it as a service under the ghrunner user.
#
#   register-runner.ps1 -Token <token>
#
# The token comes from the repository's Settings > Actions > Runners > New
# self-hosted runner page, and lasts an hour. Run as an administrator.

param(
    [Parameter(Mandatory = $true)][string]$Token,
    [string]$Name = 'banane-win',
    # GitHub adds self-hosted, Windows and X64 itself.
    [string]$Labels = 'banane-win'
)

$ErrorActionPreference = 'Stop'
Set-Location C:\actions-runner

$pw = Get-Content -Raw C:\bootstrap\runner-password.txt
$common = @('--unattended', '--url', 'https://github.com/pommelabs/banane', '--token', $Token)

if (Test-Path .runner) {
    # Already registered: replace the registration, keeping the work folder.
    .\config.cmd remove --token $Token
}
.\config.cmd @common --name $Name --labels $Labels --work 'C:\actions-runner\_work' `
    --runasservice --windowslogonaccount ".\ghrunner" --windowslogonpassword $pw --replace
if ($LASTEXITCODE -ne 0) { throw "config.cmd failed with $LASTEXITCODE" }

Get-Service actions.runner.* | Format-Table -AutoSize Name, Status, StartType
