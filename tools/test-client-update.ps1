# Run by .github/workflows/client-update.yml. It installs and removes the real client, so do
# not run it on a computer that uses OneDesk.
$ErrorActionPreference = 'Stop'
Set-Location "$PSScriptRoot\.."
if (Get-Service OneDeskClient -ErrorAction SilentlyContinue) { throw 'OneDesk Client is installed here already' }
$t = Join-Path $env:TEMP 'onedesk-update-test'
New-Item -ItemType Directory -Force "$t\old", "$t\new", "$t\www" | Out-Null
$www = "$t\www"
function Cargo { & cargo.exe @args; if ($LASTEXITCODE) { throw "cargo $args failed" } }
function Check($ok, $what) { if ($ok) { Write-Host "ok    $what" } else { Show; throw "FAILED: $what" } }
function Show {
    Get-Content "$env:ProgramData\OneDesk\update.json" -ErrorAction SilentlyContinue | Out-Host
    Get-ChildItem -Recurse "$env:ProgramData\OneDesk", "$env:ProgramFiles\OneDesk Client" -ErrorAction SilentlyContinue | Out-Host
    Get-Process onedesk* -ErrorAction SilentlyContinue | Select-Object Id, SessionId, Path | Out-Host
}
function Until($seconds, [scriptblock]$is) { for ($i = 0; $i -lt $seconds; $i++) { if (& $is) { return $true }; Start-Sleep 1 }; $false }
function Hash($f) { if (Test-Path $f) { (Get-FileHash $f).Hash } }

# Two versions that trust a key made just now and look for updates on this machine.
Cargo build -q -p common --example sign
$env:ONEDESK_TEST_KEY = (& target\debug\examples\sign.exe new "$t\key").Trim()
$env:ONEDESK_TEST_URL = 'http://127.0.0.1:8099'
foreach ($v in 'old', 'new') {
    if ($v -eq 'new') { $env:ONEDESK_TEST_VERSION = '99.0.0' }
    Remove-Item Env:CH_KIND, Env:CH_PAYLOAD -ErrorAction SilentlyContinue
    Cargo build -q --profile quick -p client
    Copy-Item target\quick\onedesk-client.exe "$t\$v\"
    $env:CH_KIND = 'client'; $env:CH_PAYLOAD = "$t\$v\onedesk-client.exe"
    Cargo build -q --profile quick -p setup
    Copy-Item target\quick\setup.exe "$t\$v\OneDeskClient-Setup.exe"
}
Remove-Item Env:CH_KIND, Env:CH_PAYLOAD, Env:ONEDESK_TEST_VERSION
Cargo build -q --profile quick -p hub --example watch
Copy-Item target\quick\examples\watch.exe $t
function Publish($version) {
    Copy-Item "$t\new\OneDeskClient-Setup.exe" $www -Force
    $l = & target\debug\examples\sign.exe "$t\key" $version "$www\OneDeskClient-Setup.exe"
    if ($LASTEXITCODE) { throw 'signing failed' }
    [IO.File]::WriteAllText("$www\update.txt", (($l -join "`n") + "`n"))
}
$exe = "$env:ProgramFiles\OneDesk Client\onedesk-client.exe"
$data = "$env:ProgramData\OneDesk"
$web = Start-Process python -ArgumentList '-m', 'http.server', '8099', '--bind', '127.0.0.1', '--directory', $www -PassThru -NoNewWindow
try {
    # A program that is not the one in the signed list.
    Publish '99.0.0'
    [IO.File]::AppendAllText("$www\OneDeskClient-Setup.exe", 'x')
    Start-Process "$t\old\OneDeskClient-Setup.exe" '/S' -Wait
    Check ((Get-Service OneDeskClient).Status -eq 'Running') 'the client is installed and its service runs'
    Check (Until 30 { Get-Process onedesk-client -ErrorAction SilentlyContinue | Where-Object SessionId -ne 0 }) 'its agent runs in the session with the screen'
    Start-Sleep 25
    Check ((Hash $exe) -eq (Hash "$t\old\onedesk-client.exe")) 'a changed download is not installed'

    # The right program with a signature by somebody else.
    Publish '99.0.0'
    $l = [IO.File]::ReadAllText("$www\update.txt")
    [IO.File]::WriteAllText("$www\update.txt", $(if ($l[0] -eq '0') { '1' } else { '0' }) + $l.Substring(1))
    Restart-Service OneDeskClient
    Start-Sleep 25
    Check ((Hash $exe) -eq (Hash "$t\old\onedesk-client.exe")) 'a wrong signature is refused'

    # The real thing. The service is set to manual start, which has to stay so.
    Publish '99.0.0'
    Set-Service OneDeskClient -StartupType Manual
    $keys = Hash "$data\client.json"
    Restart-Service OneDeskClient
    Check (Until 90 { (Hash $exe) -eq (Hash "$t\new\onedesk-client.exe") }) 'it updated itself'
    Check (Until 40 { (Get-Service OneDeskClient).Status -eq 'Running' -and (Get-Process onedesk-client -ErrorAction SilentlyContinue) }) 'the new version runs'
    Check ((Hash "$data\client.json") -eq $keys) 'the pairings are unchanged'
    Check ((Get-Service OneDeskClient).StartType -eq 'Manual') 'the start-up setting is unchanged'
    $id = (Get-Process onedesk-client | Sort-Object Id | ForEach-Object Id) -join ','
    Start-Sleep 25
    Check (((Get-Process onedesk-client | Sort-Object Id | ForEach-Object Id) -join ',') -eq $id) 'it stays there and does not update again'

    function Ask($request) {
        $pipe = New-Object IO.Pipes.NamedPipeClientStream('.', 'OneDeskClient', 'InOut')
        $pipe.Connect(5000)
        $b = [Text.Encoding]::UTF8.GetBytes("$request`n"); $pipe.Write($b, 0, $b.Length); $pipe.Flush()
        (New-Object IO.StreamReader $pipe).ReadLine() | ConvertFrom-Json
        $pipe.Dispose()
    }
    Check ((Ask '"Status"').notify -eq $true) 'notifications are on at first'
    Check ((Ask '{"Notify":false}').notify -eq $false) 'they can be switched off'
    Restart-Service OneDeskClient
    Check (Until 30 { try { (Ask '"Status"').notify -eq $false } catch { $false } }) 'and stay off after a restart'

    # Watching without control, over a real connection.
    $token = (Ask '"NewToken"').token[0]
    & "$t\watch.exe" 127.0.0.1:47820 $token
    Check ($LASTEXITCODE -eq 0) 'watching shows the screen and changes nothing'

    Start-Process "$env:ProgramFiles\OneDesk Client\uninstall.exe" '/S', '--uninstall' -Wait
    Check (Until 20 { -not (Test-Path "$env:ProgramFiles\OneDesk Client") }) 'uninstalling removes the program'
    Check (-not (Test-Path $data)) 'and its data'
    Check (-not (Get-Service OneDeskClient -ErrorAction SilentlyContinue)) 'and the service'
    Write-Host 'All passed.'
} finally {
    Stop-Process -Id $web.Id -ErrorAction SilentlyContinue
}
