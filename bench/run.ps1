<#
Repeatable benchmark: first pixel (launch until the test image's marker is on screen) and idle
memory for fastview, JPEGView, plus hyperfine for the no-window --info path.
Usage: pwsh bench\run.ps1 [-Runs 9]
Needs: cargo build --release; bench\images (see bench\README.md); JPEGView in bench\jpegview\x\JPEGView64.
All windows open on a hidden desktop (fvbench relaunches itself there); nothing shows on screen.
Windows Photos is not measured: it can only open on the visible desktop.
#>
param([int]$Runs = 9)
$root = Resolve-Path "$PSScriptRoot\.."
$bin = "$root\target\release"
$out = "$PSScriptRoot\results\$(Get-Date -Format 'yyyyMMdd-HHmmss').md"
$apps = @('--app', "fastview=$bin\fastview.exe", '--app', "JPEGView=$root\bench\jpegview\x\JPEGView64\JPEGView.exe")
$imgs = 'jpg\photo4k.jpg', 'png\large.png', 'webp\photo.webp', 'gif\anim.gif', 'heic\photo.heic' | ForEach-Object { "$root\bench\images\$_" }
$cpu = (Get-CimInstance Win32_Processor).LoadPercentage
"## fastview benchmark $(Get-Date -Format s)  (system CPU load at start: $cpu%)" | Out-File $out -Encoding utf8
& "$bin\fvbench.exe" run --runs $Runs @apps @imgs | Out-File $out -Append -Encoding utf8
"`n### --info (no window), hyperfine" | Out-File $out -Append -Encoding utf8
$hcmd = ("$bin\fastview.exe --info $($imgs[0])") -replace '\\', '/'
hyperfine -N --warmup 5 --runs 50 $hcmd --style basic 2>&1 | Out-File $out -Append -Encoding utf8
"`n### exe size" | Out-File $out -Append -Encoding utf8
"{0:N2} MB" -f ((Get-Item "$bin\fastview.exe").Length / 1MB) | Out-File $out -Append -Encoding utf8
Get-Content $out
