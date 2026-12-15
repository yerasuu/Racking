<#
Set up this Windows machine as a Racking agent. Run it in PowerShell on the machine that joins.
  powershell -ExecutionPolicy Bypass -File scripts\lan\client-windows.ps1 -Server http://HOST:7878 [-Code CODE] [-DryRun]
- checks that the server answers (GET /help needs no token)
- installs rack.exe and racking-mcp.exe with install\install.ps1 when they are not on PATH
- with -Code: rack join CODE --server URL (an existing rack.conf is kept as rack.conf.bak by --force)
- writes %APPDATA%\rack\worker-settings.json from `rack policy settings`
Registering the MCP tools and starting the session stay yours: the last lines print the commands.
NOT TESTED: written on Linux, never run on Windows.
#>
param(
  [Parameter(Mandatory = $true)][string]$Server,
  [string]$Code = '',
  [switch]$DryRun
)
$ErrorActionPreference = 'Stop'
if ($Server -notmatch '^http://[^/]+$') { throw '-Server must look like http://HOST:7878' }
$hostName = ([uri]$Server).Host
if ($hostName -notmatch '^(10\.|192\.168\.|172\.(1[6-9]|2[0-9]|3[01])\.|127\.|169\.254\.)' -and $hostName -ne 'localhost' -and $hostName -notmatch '\.(local|lan)$') {
  throw "refusing $Server: Racking has no TLS and is for the local network only (private address or a .local/.lan name)"
}
Set-Location (Join-Path $PSScriptRoot '..\..')

function Step([scriptblock]$Block, [string]$Text) {
  if ($DryRun) { Write-Host "[dry-run] $Text" } else { & $Block }
}

try { Invoke-WebRequest -UseBasicParsing -TimeoutSec 5 "$Server/help" | Out-Null }
catch { throw "no answer from $Server/help: is the server up and this machine on the LAN?" }
Write-Host "server answers: $Server"

if (-not (Get-Command rack -ErrorAction SilentlyContinue) -or -not (Get-Command racking-mcp -ErrorAction SilentlyContinue)) {
  Step { & powershell -ExecutionPolicy Bypass -File install\install.ps1 } 'install\install.ps1'
  $env:Path = "$env:LOCALAPPDATA\Racking\bin;$env:Path"
}
if (-not $DryRun) { rack --version }

$conf = Join-Path $env:APPDATA 'rack'
$confFile = Join-Path $conf 'rack.conf'
if ($Code) {
  if (Test-Path $confFile) {
    Write-Host "an existing $confFile will be kept as rack.conf.bak (--force)"
    Step { rack join $Code --server $Server --force } "rack join CODE --server $Server --force"
  } else {
    Step { rack join $Code --server $Server } "rack join CODE --server $Server"
  }
} elseif (-not (Test-Path $confFile)) {
  Write-Host 'no rack.conf yet: ask the owner for a pairing code and run again with -Code CODE'
}

if (-not $DryRun -and (Test-Path $confFile)) {
  $settings = Join-Path $conf 'worker-settings.json'
  rack policy settings | Set-Content -Encoding utf8 $settings
  Write-Host "wrote $settings"
  rack mode
}

Write-Host @"

Register the tools once:   claude mcp add --scope user --transport stdio racking -- racking-mcp
Start a worker session:    claude --settings $conf\worker-settings.json
Mode (default auto):       rack mode set profile | auto | off   (see rack help mode)
"@
