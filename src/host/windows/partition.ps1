# Creates the temporary partition, and gives it a drive letter once it's formatted. Before that,
# Windows would ask the user whether to format it.
$partition = New-Partition -DiskNumber $env:TUXSCULPT_DISK -Size ([uint64]$env:TUXSCULPT_SIZE)
try {
    $null = $partition | Format-Volume -FileSystem FAT32 -NewFileSystemLabel $env:TUXSCULPT_LABEL
    $partition | Add-PartitionAccessPath -AssignDriveLetter
    $partition = Get-Partition | Where-Object { $_.Guid -eq $partition.Guid }
    if (-not [char]::IsLetter($partition.DriveLetter)) { throw 'No drive letter is free.' }
} catch {
    $partition | Remove-Partition -Confirm:$false
    throw
}
[ordered]@{
    id = $partition.Guid
    folder = "$($partition.DriveLetter):\"
} | ConvertTo-Json -Compress
