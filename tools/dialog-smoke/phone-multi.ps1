# A connected phone (MTP) under This PC: start the picker directly at its internal storage
# through the shell's own children (`--folder-device`, because the storage item's desktop
# absolute parsing name is not accepted by SHCreateItemFromParsingName), select every file with
# Ctrl+A, and answer with Open. The probe's `GetResults` count and the DLL's `picked N item(s)`
# must agree and be more than one. SKIP when no portable device is connected.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'phone-multi'
Initialize-Smoke -Profile $Profile -Root $Root | Out-Null

$sh = New-Object -ComObject Shell.Application
$pc = $sh.NameSpace(17)
$phone = $pc.Items() | Where-Object { $_.IsFolder -and $_.Path -like '::{20D04FE0-3AEA-1069-A2D8-08002B30309D}\\\?\usb#*' } | Select-Object -First 1
if (-not $phone) {
    Skip-Smoke -Name $name -Reason 'no portable (MTP) device under This PC'
}
$storage = $phone.GetFolder.Items() | Where-Object { $_.IsFolder } | Select-Object -First 1
if (-not $storage) {
    Skip-Smoke -Name $name -Reason 'the portable device has no storage folder'
}
$chain = "$($phone.Name)|$($storage.Name)"
$allItems = @($storage.GetFolder.Items())
$fileCount = @($allItems | Where-Object { -not $_.IsFolder }).Count
$folderCount = @($allItems | Where-Object { $_.IsFolder }).Count

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$probe = $null
try {
    $probe = Start-ProbePicker -Arguments @('--multi', "--folder-device=$chain") -Tag 'phone-multi'
    if (-not $probe.Found) {
        Skip-Smoke -Name $name -Reason 'the picker window did not appear'
    }
    Start-Sleep -Milliseconds 1800
    $h = $probe.Hwnd

    # The list has the keyboard when the dialog opens; Ctrl+A takes every file it lists.
    $selected = Invoke-CtrlKey -Hwnd $h -Vk 0x41
    $many = Wait-Until -TimeoutSeconds 15 -Condition {
        $text = Get-ProbeLog -Path $probe.LogPath
        $m = [regex]::Matches($text, 'results=(\d+)')
        $m.Count -gt 0 -and [int]$m[$m.Count - 1].Groups[1].Value -gt 1
    }
    [void](Assert-True -Condition $many -Label 'Ctrl+A selects more than one phone file')
    if (-not $many) { throw 'phone multi-selection did not happen' }

    [void](Set-PickerForeground -Hwnd $h -TimeoutSeconds 5 -ClickInert)
    Invoke-PickerClickCorner -Hwnd $h -Right 192 -Bottom 42 -SettleMs 1000    # Open (the split button's primary part)
    [void](Wait-Until -TimeoutSeconds 20 -Condition { $probe.Probe.HasExited })

    $text = Get-ProbeLog -Path $probe.LogPath
    [void](Assert-Contains -Text $text -Needle 'Show -> Ok' -Label 'the phone multi-select dialog answered')
    $result = [regex]::Match($text, 'results: (\d+)')
    [void](Assert-True -Condition $result.Success -Label 'the probe read GetResults')
    if ($result.Success) {
        [void](Assert-True -Condition ([int]$result.Groups[1].Value -gt 1) -Label 'GetResults holds more than one phone item')
        [void](Assert-Equal -Actual ([int]$result.Groups[1].Value) -Expected $fileCount -Label 'Ctrl+A answers every file and leaves the folders out')
    }
    $dll = Get-DialogLog -ProcessId $probe.Probe.Id
    $picked = [regex]::Match($dll, 'picked (\d+) item')
    [void](Assert-True -Condition $picked.Success -Label 'the DLL wrote how many items the picker answered')
    if ($picked.Success -and $result.Success) {
        [void](Assert-True -Condition ($picked.Groups[1].Value -eq $result.Groups[1].Value) -Label 'the answer and GetResults agree on the phone item count')
    }
    [void](Assert-True -Condition ($allItems.Count -eq $fileCount + $folderCount) -Label "the storage's items are files or folders ($fileCount files, $folderCount folders)")

    Stop-ProbePicker -Probe $probe
    $probe = $null

    # One shell file, not a file-system path: GetResult's shell item and GetFileName must be the
    # phone item's shown name, not an internal GUID. Pick a Pictures folder that holds only
    # files, so the first row is a file (Down would open a folder row instead).
    $pictures = $storage.GetFolder.Items() | Where-Object { $_.Name -eq 'Pictures' } | Select-Object -First 1
    $leaf = $null
    $singleName = $null
    if ($pictures) {
        foreach ($candidate in @($pictures.GetFolder.Items() | Where-Object { $_.IsFolder })) {
            $children = @($candidate.GetFolder.Items())
            if ($children.Count -gt 0 -and @($children | Where-Object { $_.IsFolder }).Count -eq 0) {
                $leaf = $candidate
                $singleName = $children[0].Name
                break
            }
        }
    }
    if (-not $leaf -or -not $singleName) {
        Add-SmokeFailure 'the phone has no file-only folder to pick a single file from'
    }
    $probe = Start-ProbePicker -Arguments @('--result-item', "--folder-device=$chain|Pictures|$($leaf.Name)") -Tag 'phone-single'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the single phone file phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        # The chosen folder holds only files: its first row is the file to answer.
        Invoke-PickerKey -Hwnd $h -Vk 0x28
        Start-Sleep -Milliseconds 500
        [void](Set-PickerForeground -Hwnd $h -TimeoutSeconds 5 -ClickInert)
        Invoke-PickerClickCorner -Hwnd $h -Right 192 -Bottom 42 -SettleMs 1000
        [void](Wait-Until -TimeoutSeconds 20 -Condition { $probe.Probe.HasExited })
        $single = Get-ProbeLog -Path $probe.LogPath
        [void](Assert-Contains -Text $single -Needle 'Show -> Ok' -Label 'the single phone file dialog answered')
        [void](Assert-Match -Text $single -Regex 'result item: display="[^"]+" parsing="::\{20D04FE0-' -Label 'GetResult is the phone shell item with a shown name and a parsing name')
        [void](Assert-NotContains -Text $single -Needle 'name="{6' -Label 'GetFileName is not an internal GUID')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
Complete-Smoke -Name $name
