# A connected MTP phone and the options that decide what an answer may be. The picker starts
# at the phone through the shell's own children (`--folder-device`; the storage parsing name is
# not accepted by SHCreateItemFromParsingName). Checks:
#   - FOS_STRICTFILETYPES on a phone file: a matching type answers, another type shows the
#     message and stays (the type filter sees the listing's shown name, not an internal id);
#   - FOS_FORCEFILESYSTEM: a phone shell item, which has no file-system path, is refused;
#   - SetNavigationRoot on the storage: a child folder opens, Up above the storage is refused;
#   - a relative path typed in the name box resolves through the shell's own listings;
#   - Save at the device root keeps Windows' "Cannot save here" message, while Save inside the
#     storage (root or a subfolder) creates the file and answers its shell item. Windows' own
#     Save refuses every MTP location; this is an intentional extension.
# SKIP when no portable device is connected.
param([string]$Profile = 'fast', [string]$Root = '')

. "$PSScriptRoot\common.ps1"
$name = 'phone-options'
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
$pictures = $storage.GetFolder.Items() | Where-Object { $_.Name -eq 'Pictures' } | Select-Object -First 1
if (-not $pictures) {
    Skip-Smoke -Name $name -Reason 'the portable device has no Pictures folder'
}
$leaf = $null
$fileName = $null
foreach ($candidate in @($pictures.GetFolder.Items() | Where-Object { $_.IsFolder })) {
    $children = @($candidate.GetFolder.Items())
    if ($children.Count -gt 0 -and @($children | Where-Object { $_.IsFolder }).Count -eq 0) {
        $leaf = $candidate
        $fileName = $children[0].Name
        break
    }
}
if (-not $leaf -or -not $fileName) {
    Skip-Smoke -Name $name -Reason 'the phone has no file-only folder to test'
}
$storageChain = "$($phone.Name)|$($storage.Name)"
$leafChain = "$storageChain|Pictures|$($leaf.Name)"
$ext = [System.IO.Path]::GetExtension($fileName).TrimStart('.')
if (-not $ext) {
    Skip-Smoke -Name $name -Reason 'the phone file has no extension to filter by'
}
$otherExt = if ($ext -eq 'png') { 'jpg' } else { 'png' }

$workspace = New-SmokeWorkspace -Name $name
New-IsolatedConfig -Workspace $workspace | Out-Null
$probe = $null

<#
Starts a probe, presses the primary Open / Save button, and reports whether the dialog answered
or stayed with a message. Dismisses a message and then the dialog.
#>
function Invoke-PhoneOptionCase {
    param([string[]]$Arguments, [string]$Tag, [switch]$ExpectAnswer)

    $p = Start-ProbePicker -Arguments $Arguments -Tag "phone-options-$Tag"
    $script:lastProbe = $p
    if (-not $p.Found) {
        Add-SmokeFailure "no picker for the $Tag phase"
        return $null
    }
    Start-Sleep -Milliseconds 1500
    $script:lastPickerId = $p.Picker.Id
    [void](Set-PickerForeground -Hwnd $p.Hwnd -TimeoutSeconds 5 -ClickInert)
    Invoke-PickerClickCorner -Hwnd $p.Hwnd -Right 192 -Bottom 42 -SettleMs 900

    $answered = $false
    $message = $false
    if ($ExpectAnswer) {
        $answered = Wait-Until -TimeoutSeconds 20 -Condition { $p.Probe.HasExited }
    } else {
        $prompt = Wait-PickerPrompt -Hwnd $p.Hwnd -ProcessId $p.Picker.Id -Markers @('app picker: message:') -TimeoutSeconds 8
        $message = $prompt.Shown
        if ($prompt.Shown) {
            Invoke-PickerKey -Hwnd $prompt.Hwnd -Vk 0x0D -DelayMs 400
            Start-Sleep -Milliseconds 300
        }
        $p.Probe.Refresh()
        $answered = $p.Probe.HasExited
    }
    $log = Get-ProbeLog -Path $p.LogPath
    Stop-ProbePicker -Probe $p
    $script:lastProbe = $null
    return [pscustomobject]@{
        Answered = $answered
        Message  = $message
        Log      = $log
    }
}

try {
    Write-Host '--- a matching type on a phone file answers ---'
    $case = Invoke-PhoneOptionCase -Tag 'strict-allow' -ExpectAnswer -Arguments @(
        '--result-item', '--strict-types', "--type-ext=$ext", "--name=$fileName", "--folder-device=$leafChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Answered -Label 'a phone file that matches the type filter answers')
        [void](Assert-Contains -Text $case.Log -Needle 'Show -> Ok' -Label 'the matching-type phone dialog answered')
        [void](Assert-Contains -Text $case.Log -Needle 'result item: display=' -Label 'the answer is the phone shell item')
    }

    Write-Host '--- another type on the same phone file is refused ---'
    $case = Invoke-PhoneOptionCase -Tag 'strict-refuse' -Arguments @(
        '--strict-types', "--type-ext=$otherExt", "--name=$fileName", "--folder-device=$leafChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Message -Label 'FOS_STRICTFILETYPES shows the message for a phone file')
        [void](Assert-True -Condition (-not $case.Answered) -Label 'the phone file of another type does not answer')
        [void](Assert-NotContains -Text $case.Log -Needle 'Show -> Ok' -Label 'the refused phone file did not answer')
    }

    Write-Host '--- FOS_FORCEFILESYSTEM refuses a phone shell item ---'
    $case = Invoke-PhoneOptionCase -Tag 'force-filesystem' -Arguments @(
        '--force-filesystem', "--name=$fileName", "--folder-device=$leafChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Message -Label 'FOS_FORCEFILESYSTEM shows the message for a phone file')
        [void](Assert-True -Condition (-not $case.Answered) -Label 'FOS_FORCEFILESYSTEM does not answer a phone file')
    }

    Write-Host '--- SetNavigationRoot on the phone storage ---'
    $probe = Start-ProbePicker -Arguments @(
        '--probe-folder', "--folder-device=$storageChain", "--nav-root-device=$storageChain"
    ) -Tag 'phone-options-navroot'
    if (-not $probe.Found) {
        Add-SmokeFailure 'no picker for the phone navigation-root phase'
    } else {
        Start-Sleep -Milliseconds 1500
        $h = $probe.Hwnd
        $opened = Get-ProbeLog -Path $probe.LogPath
        $startChanges = ([regex]::Matches($opened, 'event OnFolderChange')).Count

        Invoke-PickerKey -Hwnd $h -Vk 0x28        # Down: the first storage row
        Start-Sleep -Milliseconds 300
        Invoke-PickerKey -Hwnd $h -Vk 0x0D        # Enter: walk into it
        $child = Wait-Until -TimeoutSeconds 10 -Condition {
            ([regex]::Matches((Get-ProbeLog -Path $probe.LogPath), 'event OnFolderChange')).Count -gt $startChanges
        }
        [void](Assert-True -Condition $child -Label 'a folder under the phone root opens')
        $afterChild = ([regex]::Matches((Get-ProbeLog -Path $probe.LogPath), 'event OnFolderChange')).Count

        Invoke-AltKey -Hwnd $h -Vk 0x26           # Alt+Up: back to the storage, still under the root
        $back = Wait-Until -TimeoutSeconds 8 -Condition {
            ([regex]::Matches((Get-ProbeLog -Path $probe.LogPath), 'event OnFolderChange')).Count -gt $afterChild
        }
        [void](Assert-True -Condition $back -Label 'Up to the phone root is allowed')
        $afterBack = ([regex]::Matches((Get-ProbeLog -Path $probe.LogPath), 'event OnFolderChange')).Count

        Invoke-AltKey -Hwnd $h -Vk 0x26           # Alt+Up above the root: refused
        $refused = Wait-Until -TimeoutSeconds 8 -Condition {
            (Get-DialogLog -ProcessId $probe.Picker.Id).Contains('refused (navigation root')
        }
        [void](Assert-True -Condition $refused -Label 'Up above the phone storage is refused')
        $afterRefused = ([regex]::Matches((Get-ProbeLog -Path $probe.LogPath), 'event OnFolderChange')).Count
        [void](Assert-Equal -Actual $afterRefused -Expected $afterBack -Label 'the refused Up moved nothing')
        [void](Assert-True -Condition (-not $probe.Probe.HasExited) -Label 'the phone navigation-root dialog stays open')
        Stop-ProbePicker -Probe $probe
        $probe = $null
    }

    Write-Host '--- a relative path inside the phone storage ---'
    $relative = "Pictures\$($leaf.Name)\$fileName"
    $case = Invoke-PhoneOptionCase -Tag 'relative' -ExpectAnswer -Arguments @(
        '--result-item', "--name=$relative", "--folder-device=$storageChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Answered -Label 'a relative phone path answers')
        [void](Assert-Contains -Text $case.Log -Needle 'Show -> Ok' -Label 'the relative path answered the dialog')
        [void](Assert-Contains -Text $case.Log -Needle 'result item: display=' -Label 'the relative path answered a phone shell item')
        [void](Assert-Contains -Text $case.Log -Needle "name=`"$fileName`"" -Label 'GetFileName is the relative path file name')
    }

    Write-Host '--- a typed relative path is type-checked by its shown name ---'
    $case = Invoke-PhoneOptionCase -Tag 'relative-strict' -Arguments @(
        '--strict-types', "--type-ext=$otherExt", "--name=$relative", "--folder-device=$storageChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Message -Label 'a relative phone path of another type is refused')
        [void](Assert-True -Condition (-not $case.Answered) -Label 'the mismatching relative phone path does not answer')
    }

    Write-Host '--- Save at the device root is refused, as Windows does ---'
    $case = Invoke-PhoneOptionCase -Tag 'save-device-root' -Arguments @(
        '--save', '--name=rf-phone-save.txt', "--folder-device=$($phone.Name)"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Message -Label 'Save at the device root shows "Cannot save here"')
        [void](Assert-True -Condition (-not $case.Answered) -Label 'Save at the device root does not answer')
    }

    Write-Host '--- Save inside the phone storage answers ---'
    $case = Invoke-PhoneOptionCase -Tag 'save-storage' -ExpectAnswer -Arguments @(
        '--save', '--result-item', '--name=rf-phone-save.txt', "--folder-device=$storageChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Answered -Label 'Save in the phone storage answers')
        [void](Assert-Contains -Text $case.Log -Needle 'Show -> Ok' -Label 'the phone storage Save answered the app')
        [void](Assert-Contains -Text $case.Log -Needle 'result item: display="rf-phone-save.txt"' -Label 'the answer is the new phone shell item')
        [void](Assert-True -Condition ([bool]$storage.GetFolder.ParseName('rf-phone-save.txt')) -Label 'the file exists in the phone storage')
    }

    Write-Host '--- Save inside a phone subfolder answers ---'
    $case = Invoke-PhoneOptionCase -Tag 'save-subfolder' -ExpectAnswer -Arguments @(
        '--save', '--result-item', '--name=rf-phone-save-sub.txt', "--folder-device=$leafChain"
    )
    if ($case) {
        [void](Assert-True -Condition $case.Answered -Label 'Save in a phone subfolder answers')
        [void](Assert-Contains -Text $case.Log -Needle 'Show -> Ok' -Label 'the phone subfolder Save answered the app')
        [void](Assert-Contains -Text $case.Log -Needle 'result item: display="rf-phone-save-sub.txt"' -Label 'the answer is the new subfolder shell item')
        [void](Assert-True -Condition ([bool]$leaf.GetFolder.ParseName('rf-phone-save-sub.txt')) -Label 'the file exists in the phone subfolder')
    }
} catch {
    Add-SmokeFailure "unexpected: $($_.Exception.Message)"
} finally {
    if ($probe) { Stop-ProbePicker -Probe $probe }
    if ($script:lastProbe) { Stop-ProbePicker -Probe $script:lastProbe }
    $left = $storage.GetFolder.ParseName('rf-phone-save.txt')
    if ($left) { $left.InvokeVerb('delete') }
    $left = $leaf.GetFolder.ParseName('rf-phone-save-sub.txt')
    if ($left) { $left.InvokeVerb('delete') }
    Remove-SmokeWorkspace -Path $workspace
}

if ($global:SmokeFailures -gt 0) { Complete-Smoke -Name $name }
Complete-Smoke -Name $name
