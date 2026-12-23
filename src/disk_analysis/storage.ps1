$ErrorActionPreference='Stop'
$ProgressPreference='SilentlyContinue'
[Console]::OutputEncoding=[Text.UTF8Encoding]::new($false)
$disks=@(Get-Partition -DriveLetter '@LETTER@' | Get-Disk)
$physical=@(Get-PhysicalDisk -ErrorAction SilentlyContinue)
foreach($d in $disks){
  $members=@()
  if($d.BusType -in 'Spaces','Storage Spaces','16'){
    $members=@(Get-VirtualDisk -ErrorAction SilentlyContinue | Where-Object { (($_ | Get-Disk -ErrorAction SilentlyContinue).Number -contains $d.Number) } | Get-PhysicalDisk -ErrorAction SilentlyContinue)
  }else{
    $members=@($physical | Where-Object { ($d.UniqueId -and $_.UniqueId -eq $d.UniqueId) -or ($_.DeviceId -eq $d.Number -and $_.FriendlyName -eq $d.FriendlyName) })
    if($members.Count -ne 1){ $members=@() }
  }
  $mapped=$members.Count -gt 0
  if(!$mapped){$members=@($d)}
  foreach($m in $members){
    $r=$null
    try {
      if($mapped){$r=Get-StorageReliabilityCounter -PhysicalDisk $m}
      else{$r=Get-StorageReliabilityCounter -Disk $m}
    }catch{}
    [ordered]@{
      number=$(if($d.BusType -eq 'NVMe'){$d.Number})
      model=$m.FriendlyName
      bus=[string]$m.BusType
      media=[string]$m.MediaType
      serial=$m.SerialNumber
      firmware=$m.FirmwareVersion
      size=$m.Size
      health=[string]$m.HealthStatus
      temp=$r.Temperature
      wear=$r.Wear
      hours=$r.PowerOnHours
      read=$r.ReadErrorsUncorrected
      write=$r.WriteErrorsUncorrected
    } | ConvertTo-Json -Compress
  }
}
