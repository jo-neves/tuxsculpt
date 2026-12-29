# Changes the size of a partition, unless Windows can't.
$partition = Get-Partition | Where-Object { $_.Guid -eq $env:TUXSCULPT_PARTITION }
if (-not $partition) { throw 'The partition is gone.' }
$size = [uint64]$env:TUXSCULPT_SIZE
$limits = $partition | Get-PartitionSupportedSize
$fits = $size -ge $limits.SizeMin -and $size -le $limits.SizeMax
if ($fits) { $partition | Resize-Partition -Size $size }
[ordered]@{
    fits = $fits
    smallest = [uint64]$limits.SizeMin
} | ConvertTo-Json -Compress
