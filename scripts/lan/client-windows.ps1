<#
Set up this Windows machine as a Crewwire agent. Run it in PowerShell on the machine that joins.
  powershell -ExecutionPolicy Bypass -File scripts\lan\client-windows.ps1 -Server http://HOST:7878 [-Code CODE | -Token [-Force]] [-DryRun]
- checks that the server answers (GET /help needs no token)
- installs crew.exe and crewwire-mcp.exe with install\install.ps1 when they are not on PATH
- with -Code: crew join CODE --server URL (an existing crew.conf is kept as crew.conf.bak by --force)
- with -Token (the main agent): writes crew.conf (url and token) from the environment variable CREW_TOKEN or a
  hidden prompt, never from an argument; refuses to overwrite one unless -Force (the old one is kept as crew.conf.bak)
- writes %APPDATA%\crew\worker-settings.json from `crew policy settings`
Registering the MCP tools and starting the session stay yours: the last lines print the commands.
NOT TESTED: written on Linux, never run on Windows.
#>
param(
  [Parameter(Mandatory = $true)][string]$Server,
  [string]$Code = '',
  [switch]$Token,
  [switch]$Force,
  [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
if ($Server -notmatch '^http://[^/]+$') { throw '-Server must look like http://HOST:7878' }
$hostName = ([uri]$Server).Host
if ($hostName -notmatch '^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|127\.|169\.254\.)' -and $hostName -ne 'localhost' -and $hostName -notmatch '\.(local|lan)$') {
  throw "refusing $Server: Crewwire has no TLS and is for the local network only (private address or a .local/.lan name)"
}
Set-Location (Join-Path $PSScriptRoot '..\..')

function Step([scriptblock]$Block, [string]$Text) {
  if ($DryRun) { Write-Host "[dry-run] $Text" } else { & $Block }
}

try { Invoke-WebRequest -UseBasicParsing -TimeoutSec 5 "$Server/help" | Out-Null }
catch { throw "no answer from $Server/help: is the server up and this machine on the LAN?" }
Write-Host "server answers: $Server"

if (-not (Get-Command crew -ErrorAction SilentlyContinue) -or -not (Get-Command crewwire-mcp -ErrorAction SilentlyContinue)) {
  Step { & powershell -ExecutionPolicy Bypass -File install\install.ps1 } 'install\install.ps1'
  $env:Path = "$env:LOCALAPPDATA\crewwire\bin;$env:Path"
}
if (-not $DryRun) { crew --version }

$conf = Join-Path $env:APPDATA 'crew'
$confFile = Join-Path $conf 'crew.conf'
if ($Token) {
  if ($Code) { throw '-Token and -Code are exclusive' }
  if ((Test-Path $confFile) -and -not $Force) { throw "$confFile exists: not overwritten (use -Force; the old one is kept as crew.conf.bak)" }
  if ($DryRun) { Write-Host "[dry-run] would read the token from CREW_TOKEN or a prompt and write $confFile for $Server" }
  else {
    $tok = $env:CREW_TOKEN
    if (-not $tok) {
      $sec = Read-Host 'token of this agent (not shown)' -AsSecureString
      $tok = [Runtime.InteropServices.Marshal]::PtrToStringAuto([Runtime.InteropServices.Marshal]::SecureStringToBSTR($sec))
    }
    if ($tok -notmatch '^[\x21-\x7e]{16,}$' -or $tok -match '["\\]') { throw 'that does not look like a token' }
    New-Item -ItemType Directory -Force $conf | Out-Null
    if (Test-Path $confFile) { Copy-Item $confFile "$confFile.bak" -Force }
    Set-Content -Encoding ascii -Path $confFile -Value "url = `"$Server`"", "token = `"$tok`""
    icacls $confFile /inheritance:r /grant:r "$($env:USERNAME):F" | Out-Null
    Write-Host "wrote $confFile (readable by this user only)"
  }
} elseif ($Code) {
  if (Test-Path $confFile) {
    Write-Host "an existing $confFile will be kept as crew.conf.bak (--force)"
    Step { crew join $Code --server $Server --force } "crew join CODE --server $Server --force"
  } else {
    Step { crew join $Code --server $Server } "crew join CODE --server $Server"
  }
} elseif (-not (Test-Path $confFile)) {
  Write-Host 'no crew.conf yet: ask the owner for a pairing code and run again with -Code CODE'
}

if (-not $DryRun -and (Test-Path $confFile)) {
  $settings = Join-Path $conf 'worker-settings.json'
  crew policy settings | Set-Content -Encoding utf8 $settings
  Write-Host "wrote $settings"
  crew mode
}

Write-Host @"

Register the tools once:   claude mcp add --scope user --transport stdio crewwire -- crewwire-mcp
Start a worker session:    claude --settings $conf\worker-settings.json
Mode (default auto):       crew mode set profile | auto | off   (see crew help mode)
"@
