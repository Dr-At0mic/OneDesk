# Builds everything into .\dist. Needs Rust, plus once:
#   rustup target add x86_64-unknown-linux-musl
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
function Run { & cargo @args; if ($LASTEXITCODE) { throw "cargo $args failed" } }
New-Item -ItemType Directory -Force dist | Out-Null
$linux = 'x86_64-unknown-linux-musl'
# The Linux hub needs a Linux compiler: built in WSL, at the same time.
$wsl = Start-Process wsl.exe -ArgumentList 'bash', './build-linux.sh' -NoNewWindow -PassThru
$null = $wsl.Handle
Run build --release -p client -p hub --bins
Run build --release -p client-linux --target $linux
foreach ($k in @(@('hub', 'onedesk', 'OneDesk-Setup'), @('client', 'onedesk-client', 'OneDeskClient-Setup'))) {
    $env:CH_KIND = $k[0]
    $env:CH_PAYLOAD = "$PSScriptRoot\target\release\$($k[1]).exe"
    Run build --release -p setup
    Copy-Item target\release\setup.exe "dist\$($k[2]).exe" -Force
}
Remove-Item Env:CH_KIND, Env:CH_PAYLOAD
Copy-Item "target\$linux\release\onedesk-client-linux" dist\onedesk-client-linux -Force
$wsl.WaitForExit()
if ($wsl.ExitCode) { throw 'The Linux hub was not built. It needs WSL with Rust and g++; see build-linux.sh' }
Get-ChildItem dist | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
