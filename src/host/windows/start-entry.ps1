# Adds an entry to the firmware's boot menu for TUXSCULPT_FILE on a partition. With TUXSCULPT_FROM, that's
# the EFI partition that Windows starts from, which gets the files in that folder first, and only the next
# start uses the entry.
#
# The firmware also compares the partition's number. Windows sorts the numbers on the disk but not the ones
# it uses itself, so they can differ for a new partition. The one it starts from keeps its number.
$from = $env:TUXSCULPT_FROM
$partition = Get-Partition | Where-Object {
    if ($from) { $_.IsSystem } else { $_.Guid -eq $env:TUXSCULPT_PARTITION }
} | Select-Object -First 1
if (-not $partition) { throw 'The partition is gone.' }
$had_letter = [char]::IsLetter($partition.DriveLetter)
if (-not $had_letter) { $partition | Add-PartitionAccessPath -AssignDriveLetter }
$letter = (Get-Partition | Where-Object { $_.Guid -eq $partition.Guid }).DriveLetter
function Invoke-Bcd {
    $printed = & bcdedit.exe @args 2>&1
    if ($LASTEXITCODE -ne 0) { throw "bcdedit said: $printed" }
    "$printed"
}
try {
    if ($from) {
        $folder = "${letter}:$(Split-Path $env:TUXSCULPT_FILE)"
        $null = New-Item -ItemType Directory -Force -Path $folder
        Copy-Item -Path "$from\*" -Destination $folder -Force
    }
    # The copy of Windows' own entry has settings that only Windows understands.
    $id = [regex]::Match((Invoke-Bcd /copy '{bootmgr}' /d $env:TUXSCULPT_NAME), '\{[0-9a-fA-F-]{36}\}').Value
    try {
        $null = Invoke-Bcd /set $id device "partition=${letter}:"
        $null = Invoke-Bcd /set $id path $env:TUXSCULPT_FILE
        foreach ($name in 'locale', 'inherit', 'default', 'resumeobject', 'displayorder', 'toolsdisplayorder', 'timeout') {
            $null = & cmd.exe /c "bcdedit.exe /deletevalue $id $name >nul 2>&1"
        }
        if ($from) { $null = Invoke-Bcd /set '{fwbootmgr}' bootsequence $id }
    } catch {
        $null = & cmd.exe /c "bcdedit.exe /delete $id >nul 2>&1"
        throw
    }
} finally {
    if (-not $had_letter) { $partition | Remove-PartitionAccessPath -AccessPath "${letter}:\" }
}
[ordered]@{ entry = $id } | ConvertTo-Json -Compress
