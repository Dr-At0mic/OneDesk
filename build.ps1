# Builds everything into .\dist. Needs Rust, and WSL with Rust and g++.
# With the signing key it also writes update.txt, which installed programs look for in a release.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
function Run { & cargo @args; if ($LASTEXITCODE) { throw "cargo $args failed" } }
New-Item -ItemType Directory -Force dist | Out-Null
# Left over from trying out updates, these would make programs that trust another key.
Remove-Item Env:ONEDESK_TEST_* -ErrorAction SilentlyContinue
# The Linux programs need a Linux compiler: built in WSL, at the same time.
$wsl = Start-Process wsl.exe -ArgumentList 'bash', './build-linux.sh' -NoNewWindow -PassThru
$null = $wsl.Handle
Run build --release -p client -p hub --bins
foreach ($k in @(@('hub', 'onedesk', 'OneDesk-Setup'), @('client', 'onedesk-client', 'OneDeskClient-Setup'))) {
    $env:CH_KIND = $k[0]
    $env:CH_PAYLOAD = "$PSScriptRoot\target\release\$($k[1]).exe"
    Run build --release -p setup
    Copy-Item target\release\setup.exe "dist\$($k[2]).exe" -Force
}
Remove-Item Env:CH_KIND, Env:CH_PAYLOAD
$wsl.WaitForExit()
if ($wsl.ExitCode) { throw 'The Linux programs were not built. They need WSL with Rust and g++; see build-linux.sh' }
$files = 'OneDesk-Setup.exe', 'OneDeskClient-Setup.exe', 'onedesk-linux', 'onedesk-client-linux'
$sums = $files | ForEach-Object { (Get-FileHash "dist\$_").Hash.ToLower() + "  $_" }
[IO.File]::WriteAllText("$PSScriptRoot\dist\SHA256SUMS.txt", ($sums -join "`n") + "`n")
$key = if ($env:ONEDESK_SIGNING_KEY) { $env:ONEDESK_SIGNING_KEY } else { "$HOME\.onedesk-release\update-signing-key.txt" }
Remove-Item dist\update.txt -ErrorAction SilentlyContinue
if (Test-Path $key) {
    $version = [regex]::Match((Get-Content Cargo.toml -Raw), '(?m)^version = "([^"]+)"').Groups[1].Value
    Run build -q -p common --example sign
    $list = & target\debug\examples\sign.exe $key $version ($files | ForEach-Object { "dist\$_" })
    if ($LASTEXITCODE) { throw 'The update list could not be signed' }
    [IO.File]::WriteAllText("$PSScriptRoot\dist\update.txt", ($list -join "`n") + "`n")
} else { Write-Warning 'No signing key, so no update.txt: installed programs will not find this release.' }
Get-ChildItem dist | Select-Object Name, @{ n = 'MB'; e = { [math]::Round($_.Length / 1MB, 1) } }
