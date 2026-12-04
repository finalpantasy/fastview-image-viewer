<#
.SYNOPSIS
  Per-user install of fastview and registration so it shows up in Settings > Apps > Default apps.
  No admin rights. Undo with -Uninstall.
.PARAMETER Exe
  Path to fastview.exe (default: ..\..\target\release\fastview.exe).
.PARAMETER AddToPath
  Also add the install folder to your user PATH so `fastview --info` works in any shell.
#>
param(
  [string]$Exe = $(
    $beside = Join-Path $PSScriptRoot 'fastview.exe'
    if (Test-Path $beside) { $beside } else { Join-Path $PSScriptRoot '..\..\target\release\fastview.exe' }
  ),
  [switch]$AddToPath,
  [switch]$Uninstall
)
$ErrorActionPreference = 'Stop'
$dir = Join-Path $env:LOCALAPPDATA 'Programs\fastview'
$target = Join-Path $dir 'fastview.exe'
$progId = 'Fastview.Image'
$exts = '.jpg','.jpeg','.jpe','.jfif','.png','.apng','.gif','.webp','.bmp','.dib','.heic','.heif','.avif','.jxl','.tif','.tiff','.ico'

function Notify {
  Add-Type -Namespace Fv -Name Shell -MemberDefinition '[System.Runtime.InteropServices.DllImport("shell32.dll")] public static extern void SHChangeNotify(int e, uint f, IntPtr a, IntPtr b);'
  [Fv.Shell]::SHChangeNotify(0x08000000, 0, [IntPtr]::Zero, [IntPtr]::Zero)
}

if ($Uninstall) {
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue 'HKCU:\Software\Classes\Fastview.Image', 'HKCU:\Software\Classes\Applications\fastview.exe', 'HKCU:\Software\Fastview'
  Remove-ItemProperty -ErrorAction SilentlyContinue 'HKCU:\Software\RegisteredApplications' -Name 'Fastview'
  foreach ($e in $exts) { Remove-ItemProperty -ErrorAction SilentlyContinue "HKCU:\Software\Classes\$e\OpenWithProgids" -Name $progId }
  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  [Environment]::SetEnvironmentVariable('Path', (($path -split ';' | Where-Object { $_ -and $_ -ne $dir }) -join ';'), 'User')
  Remove-Item -Recurse -Force -ErrorAction SilentlyContinue $dir
  Notify
  'fastview removed.'
  return
}

if (-not (Test-Path $Exe)) { throw "fastview.exe not found at $Exe. Build first: cargo build --release" }
New-Item -ItemType Directory -Force $dir | Out-Null
# A running viewer locks its exe; ask it to close by killing only the copy installed here.
Get-Process fastview -ErrorAction SilentlyContinue | Where-Object { $_.Path -eq $target } | Stop-Process -Force
Copy-Item -Force $Exe $target
# AVIF, JPEG XL and animated PNG decoders, loaded only when such a file is opened.
$codecs = Join-Path (Split-Path $Exe) 'fastview_codecs.dll'
if (Test-Path $codecs) { Copy-Item -Force $codecs $dir }
else { Write-Warning 'fastview_codecs.dll not found beside fastview.exe: AVIF, JPEG XL and animated PNG support is not installed.' }

$cmd = "`"$target`" `"%1`""
New-Item -Force "HKCU:\Software\Classes\$progId" -Value 'Image (fastview)' | Out-Null
# File-type icon for associated images; falls back to the app icon.
$fileIcon = Join-Path $dir 'filetype.ico'
Copy-Item -Force (Join-Path (Split-Path $Exe) 'filetype.ico') $fileIcon -ErrorAction SilentlyContinue
if (-not (Test-Path $fileIcon)) { Copy-Item -Force (Join-Path $PSScriptRoot '..\..\assets\icon\out\filetype.ico') $fileIcon -ErrorAction SilentlyContinue }
$iconValue = if (Test-Path $fileIcon) { "`"$fileIcon`"" } else { "`"$target`",0" }
New-Item -Force "HKCU:\Software\Classes\$progId\DefaultIcon" -Value $iconValue | Out-Null
New-Item -Force "HKCU:\Software\Classes\$progId\shell\open\command" -Value $cmd | Out-Null

New-Item -Force 'HKCU:\Software\Classes\Applications\fastview.exe\shell\open\command' -Value $cmd | Out-Null
$cap = 'HKCU:\Software\Fastview\Capabilities'
New-Item -Force $cap | Out-Null
Set-ItemProperty $cap ApplicationName 'fastview'
Set-ItemProperty $cap ApplicationDescription 'Very fast, very small image viewer.'
New-Item -Force "$cap\FileAssociations" | Out-Null
foreach ($e in $exts) {
  Set-ItemProperty "$cap\FileAssociations" $e $progId
  New-Item -Force "HKCU:\Software\Classes\$e\OpenWithProgids" | Out-Null
  New-ItemProperty -Force "HKCU:\Software\Classes\$e\OpenWithProgids" -Name $progId -PropertyType String -Value '' | Out-Null
}
New-Item -Force 'HKCU:\Software\RegisteredApplications' | Out-Null
Set-ItemProperty 'HKCU:\Software\RegisteredApplications' Fastview 'Software\Fastview\Capabilities'

if ($AddToPath) {
  $path = [Environment]::GetEnvironmentVariable('Path', 'User')
  if (($path -split ';') -notcontains $dir) { [Environment]::SetEnvironmentVariable('Path', "$path;$dir", 'User') }
}
Notify
@"
Installed to $target and registered.

Windows 11 does not let programs set the default app, so do this once:
  1. Settings > Apps > Default apps  (or press Win+I, search "Default apps")
  2. Type "fastview" in the search box and open it
  3. Click ".jpg", choose fastview, click Set default. Repeat for .png .webp .gif .bmp (and .heic .avif if you use them)
Quick alternative: right-click any image > Open with > Choose another app > fastview > "Always".
"@
