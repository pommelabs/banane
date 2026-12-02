# Sets up a Windows Server 2022 machine as banane's Windows build machine:
# the tools that GitHub's windows-2022 image provides and banane's Windows
# CI uses, a local user for the Actions runner service, and checkouts in
# C:\dev for development. Run as an administrator; it can run again. Systems
# Manager Run Command runs it as SYSTEM. Registering the runner needs a token
# from GitHub, so that is a separate step: register-runner.ps1.
#
# The runner user's password is random, since only the runner service uses
# it; register-runner.ps1 reads it from C:\bootstrap.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
[Net.ServicePointManager]::SecurityProtocol = [Net.SecurityProtocolType]::Tls12

New-Item -ItemType Directory -Force C:\bootstrap | Out-Null
Start-Transcript -Append C:\bootstrap\bootstrap.log

$Versions = @{
    Llvm  = '20.1.8'
    Swift = '6.4.3'
}

function Step($name) { Write-Host "=== $(Get-Date -Format s) $name" }

function Add-MachinePath($dir) {
    $path = [Environment]::GetEnvironmentVariable('Path', 'Machine')
    if (($path -split ';') -notcontains $dir) {
        [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'Machine')
    }
    if (($env:Path -split ';') -notcontains $dir) { $env:Path = "$env:Path;$dir" }
}

function Get-File($url, $out) {
    for ($i = 1; $i -le 4; $i++) {
        try { Invoke-WebRequest -UseBasicParsing $url -OutFile $out; return }
        catch { Write-Host "download failed ($i): $url $_"; Start-Sleep (10 * $i) }
    }
    throw "could not download $url"
}

function Invoke-Installer($file, $arguments, [int[]]$ok = @(0, 3010)) {
    $p = Start-Process -Wait -PassThru -FilePath $file -ArgumentList $arguments
    Write-Host "$file exit code: $($p.ExitCode)"
    if ($ok -notcontains $p.ExitCode) { throw "$file failed with $($p.ExitCode)" }
}

function Install-Choco {
    choco install --no-progress @args
    if ($LASTEXITCODE -notin 0, 3010) { throw "choco install $args failed with $LASTEXITCODE" }
}

$dl = 'C:\bootstrap\downloads'
New-Item -ItemType Directory -Force $dl | Out-Null

Step 'Windows settings'
# Long paths: Swift Build and CocoaPods write deep trees.
Set-ItemProperty HKLM:\SYSTEM\CurrentControlSet\Control\FileSystem LongPathsEnabled 1
# Developer mode lets non-elevated processes make symlinks (Swift packages).
New-Item -Force HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock | Out-Null
Set-ItemProperty HKLM:\SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock AllowDevelopmentWithoutDevLicense 1
# Defender scanning every object file slows builds a lot; GitHub's images
# turn it off entirely. Exclude only the build and toolchain folders.
foreach ($d in 'C:\actions-runner', 'C:\dev', 'C:\rust', 'C:\msys64', 'C:\bin') {
    Add-MpPreference -ExclusionPath $d -ErrorAction SilentlyContinue
}

Step 'Chocolatey'
if (-not (Get-Command choco -ErrorAction SilentlyContinue)) {
    Invoke-Expression ((New-Object Net.WebClient).DownloadString('https://community.chocolatey.org/install.ps1'))
    $env:Path = "$env:Path;$env:ProgramData\chocolatey\bin"
}
choco feature enable -n allowGlobalConfirmation | Out-Null

Step 'Git for Windows'
Install-Choco git --params "/NoShellIntegration /NoAutoCrlf"
# The runner's bash shell and the workflow's scripts use Git's bash and its
# Unix tools, as on GitHub's image.
Add-MachinePath 'C:\Program Files\Git\bin'
& 'C:\Program Files\Git\cmd\git.exe' config --system core.longpaths true

Step 'Local user for the Actions runner service'
$runnerUser = 'ghrunner'
$pwFile = 'C:\bootstrap\runner-password.txt'
if (Test-Path $pwFile) { $pw = Get-Content -Raw $pwFile } else {
    $chars = [char[]]'ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789!#%+=?'
    # Windows PowerShell 5.1 lacks RandomNumberGenerator.GetInt32.
    $bytes = New-Object byte[] 32
    [Security.Cryptography.RandomNumberGenerator]::Create().GetBytes($bytes)
    $pw = -join ($bytes | ForEach-Object { $chars[$_ % $chars.Length] })
}
$secure = ConvertTo-SecureString $pw -AsPlainText -Force
if (-not (Get-LocalUser $runnerUser -ErrorAction SilentlyContinue)) {
    New-LocalUser $runnerUser -Password $secure -PasswordNeverExpires -AccountNeverExpires `
        -Description 'GitHub Actions runner for pommelabs/banane' | Out-Null
} else {
    Set-LocalUser $runnerUser -Password $secure
}
# Installers in the workflow (Swift, gems, pacman) need an administrator,
# as on GitHub's image, where the runner is an administrator too.
Add-LocalGroupMember Administrators $runnerUser -ErrorAction SilentlyContinue
# register-runner.ps1 reads it back; only administrators can read it.
Set-Content $pwFile $pw -NoNewline
icacls $pwFile /inheritance:r /grant:r 'Administrators:F' 'SYSTEM:F' | Out-Null

Step 'Actions runner (unregistered)'
$rel = Invoke-RestMethod https://api.github.com/repos/actions/runner/releases/latest
$ver = $rel.tag_name.TrimStart('v')
if (-not (Test-Path C:\actions-runner\config.cmd)) {
    Get-File "https://github.com/actions/runner/releases/download/v$ver/actions-runner-win-x64-$ver.zip" "$dl\actions-runner.zip"
    Expand-Archive "$dl\actions-runner.zip" C:\actions-runner -Force
}
icacls C:\actions-runner /grant "${runnerUser}:(OI)(CI)M" | Out-Null

Step 'Visual Studio 2022 Build Tools (C++ and the Windows SDK)'
if (-not (Test-Path 'C:\Program Files (x86)\Microsoft Visual Studio\2022\BuildTools\VC\Tools\MSVC')) {
    Get-File https://aka.ms/vs/17/release/vs_buildtools.exe "$dl\vs_buildtools.exe"
    Invoke-Installer "$dl\vs_buildtools.exe" @('--quiet', '--wait', '--norestart', '--nocache',
        '--add', 'Microsoft.VisualStudio.Workload.VCTools', '--includeRecommended')
}

Step "LLVM $($Versions.Llvm)"
if (-not (Test-Path 'C:\Program Files\LLVM\bin\clang.exe')) {
    Get-File "https://github.com/llvm/llvm-project/releases/download/llvmorg-$($Versions.Llvm)/LLVM-$($Versions.Llvm)-win64.exe" "$dl\llvm.exe"
    Invoke-Installer "$dl\llvm.exe" @('/S')
}
Add-MachinePath 'C:\Program Files\LLVM\bin'

Step 'PowerShell 7, Python, Node, Ruby, MSYS2'
# Workflow steps with `shell: pwsh` need PowerShell 7.
Install-Choco powershell-core --install-arguments='"ADD_PATH=1"'
Install-Choco python311 --params "/InstallDir:C:\Python311"
# The workflow calls python3; Windows only has a Store stub by that name.
Copy-Item -Force C:\Python311\python.exe C:\Python311\python3.exe
Install-Choco nodejs-lts
# MSYS2's own self-extracting archive; its Chocolatey package skips
# extracting into a folder that already exists.
if (-not (Test-Path C:\msys64\usr\bin\bash.exe)) {
    Get-File https://repo.msys2.org/distrib/msys2-x86_64-latest.sfx.exe "$dl\msys2.sfx.exe"
    Invoke-Installer "$dl\msys2.sfx.exe" @('-y', '-oC:\')
    # The first login shell sets up the keyring and home folders.
    & C:\msys64\usr\bin\bash.exe -lc 'true'
}
Install-Choco ruby
# CocoaPods needs libcurl from MSYS2's UCRT64 environment.
& C:\msys64\usr\bin\bash.exe -lc 'pacman -S --noconfirm --needed mingw-w64-ucrt-x86_64-curl'

Step 'Rust (shared by the runner and development)'
[Environment]::SetEnvironmentVariable('RUSTUP_HOME', 'C:\rust\rustup', 'Machine')
[Environment]::SetEnvironmentVariable('CARGO_HOME', 'C:\rust\cargo', 'Machine')
$env:RUSTUP_HOME = 'C:\rust\rustup'; $env:CARGO_HOME = 'C:\rust\cargo'
if (-not (Test-Path C:\rust\cargo\bin\cargo.exe)) {
    Get-File https://static.rust-lang.org/rustup/dist/x86_64-pc-windows-msvc/rustup-init.exe "$dl\rustup-init.exe"
    Invoke-Installer "$dl\rustup-init.exe" @('-y', '--no-modify-path', '--default-toolchain', 'stable', '--profile', 'minimal')
}
Add-MachinePath 'C:\rust\cargo\bin'
# Everyone builds with it; the runner and dev users update it.
icacls C:\rust /grant 'Users:(OI)(CI)M' | Out-Null

Step "Swift $($Versions.Swift) for the user running this (development)"
# Swift for Windows installs per user. This installs it for whoever runs the
# script, which under Run Command is SYSTEM, the account Claude sessions
# develop as. The CI workflow installs it for the runner user on its first
# run.
$swiftUrl = "https://download.swift.org/swift-$($Versions.Swift)-release/windows10/swift-$($Versions.Swift)-RELEASE/swift-$($Versions.Swift)-RELEASE-windows10.exe"
Get-File $swiftUrl C:\bootstrap\swift-installer.exe
if (-not (Get-ChildItem -Recurse -Filter swiftc.exe -ErrorAction SilentlyContinue "$env:LOCALAPPDATA\Programs\Swift" | Select-Object -First 1)) {
    Invoke-Installer C:\bootstrap\swift-installer.exe @('/quiet', '/norestart', '/log', 'C:\bootstrap\swift-install.log')
}

Step 'Development checkouts'
foreach ($repo in 'banane', 'cerise', 'conformance') {
    if (-not (Test-Path "C:\dev\$repo\.git")) {
        & 'C:\Program Files\Git\cmd\git.exe' clone "https://github.com/pommelabs/$repo.git" "C:\dev\$repo"
    }
}
icacls C:\dev /grant 'Administrators:(OI)(CI)F' | Out-Null

Step 'Done'
Get-Date -Format s | Set-Content C:\bootstrap\done.txt
Stop-Transcript
# Services read the machine PATH only at boot, so restart before the runner
# service starts. A minute's delay lets Run Command report the result first.
shutdown.exe /r /t 60 /c 'banane bootstrap finished'
