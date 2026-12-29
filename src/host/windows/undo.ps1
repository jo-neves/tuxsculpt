# Removes the temporary partition, its entry in the firmware's boot menu, and the files that the entry
# starts. The handover can have secrets, and removing its partition would leave them on the disk, so it's
# overwritten first.
$left = $null
if ($env:TUXSCULPT_ENTRY) { $null = & cmd.exe /c "bcdedit.exe /delete $env:TUXSCULPT_ENTRY >nul 2>&1" }
if ($env:TUXSCULPT_PARTITION) {
    $temporary = Get-Partition | Where-Object { $_.Guid -eq $env:TUXSCULPT_PARTITION }
    if ($temporary) {
        $file = "$($temporary.AccessPaths | Select-Object -First 1)$env:TUXSCULPT_HANDOVER"
        try {
            if ($temporary.AccessPaths -and [IO.File]::Exists($file)) {
                $stream = [IO.File]::Open($file, 'Open', 'Write')
                try {
                    $stream.Write([byte[]]::new($stream.Length), 0, $stream.Length)
                    $stream.Flush($true)
                } finally { $stream.Dispose() }
            }
        } catch {
            # The rest is still removed, and the user gets to know at the end.
            $left = "The config, with its secrets, may still be on the disk: $($_.Exception.Message)"
        }
        $temporary | Remove-Partition -Confirm:$false
    }
}
$system = Get-Partition | Where-Object { $_.IsSystem } | Select-Object -First 1
if ($system -and $env:TUXSCULPT_PARTITION) {
    $had_letter = [char]::IsLetter($system.DriveLetter)
    if (-not $had_letter) { $system | Add-PartitionAccessPath -AssignDriveLetter }
    $letter = (Get-Partition | Where-Object { $_.Guid -eq $system.Guid }).DriveLetter
    try {
        $folder = "${letter}:$(Split-Path $env:TUXSCULPT_FILE)"
        if (Test-Path $folder) { Remove-Item -Recurse -Force $folder }
    } finally {
        if (-not $had_letter) { $system | Remove-PartitionAccessPath -AccessPath "${letter}:\" }
    }
}
if ($left) { throw $left }
