# Builds the experimental genie helper (MacDock's Genie.cs + GenieGpu.cs + VsyncDriver, plus Stubs.cs/Program.cs).
# The in-box C# compiler is enough; no Visual Studio or NuGet.
$ErrorActionPreference = 'Stop'
Set-Location $PSScriptRoot
$w = $env:WINDIR
$f = "$w\Microsoft.NET\Framework64\v4.0.30319"
$m = "$w\System32\WinMetadata"
$csc = "$f\csc.exe"
if (-not (Test-Path $csc)) { $csc = "$w\Microsoft.NET\Framework\v4.0.30319\csc.exe" }
if (-not (Test-Path $csc)) { throw "no in-box C# compiler found" }

& $csc /nologo /target:winexe /optimize+ /unsafe /win32manifest:genie.manifest `
  /r:System.Windows.Forms.dll /r:System.Drawing.dll /r:System.Numerics.dll `
  "/r:$f\WPF\UIAutomationClient.dll" "/r:$f\WPF\UIAutomationTypes.dll" "/r:$f\WPF\WindowsBase.dll" `
  "/r:$env:WINDIR\Microsoft.NET\assembly\GAC_MSIL\System.Numerics.Vectors\v4.0_4.0.0.0__b03f5f7f11d50a3a\System.Numerics.Vectors.dll" `
  "/r:$f\System.Runtime.dll" "/r:$f\System.Runtime.InteropServices.WindowsRuntime.dll" `
  "/r:$m\Windows.Foundation.winmd" "/r:$m\Windows.UI.winmd" "/r:$m\Windows.Graphics.winmd" `
  /out:rustyfiles-genie.exe Genie.cs GenieGpu.cs Vsync.cs Stubs.cs Program.cs
if ($LASTEXITCODE -ne 0) { throw "csc failed ($LASTEXITCODE)" }
Write-Host ("Built: {0}" -f (Join-Path $PSScriptRoot 'rustyfiles-genie.exe'))
