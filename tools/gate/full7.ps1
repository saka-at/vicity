# Offline only. Keep the originals and the gate run directory read-only.
param([Parameter(Mandatory)][string]$Run,[Parameter(Mandatory)][string]$Out,
    [string]$Reporter="$PSScriptRoot\..\vicity-gate.exe")
$ErrorActionPreference='Stop'
$definition="$PSScriptRoot\scenarios\suite-v2\routes.json"
$manifest=Get-Content -LiteralPath $definition -Raw | ConvertFrom-Json
$summary=Get-Content -LiteralPath "$Run\summary.json" -Raw | ConvertFrom-Json
$dry=$summary.identity.scenario -ceq 's93-v2-full7-dry'
$build=$summary.identity.build
if (($build.suite_sha256 -ne (Get-FileHash -LiteralPath $definition).Hash) -or
    $summary.identity.scenario -cnotin 's93-v2-full7','s93-v2-full7-dry') { throw 'different suite or definition' }
if (Test-Path -LiteralPath $Out) { throw 'use a new output directory' }
New-Item -ItemType Directory -Path $Out | Out-Null
if (!$dry) {
    & $Reporter suite check $definition $Run --json "$Out\check.json"
    if ($LASTEXITCODE -ne 2) { throw "expected unvalidated suite exit 2, got $LASTEXITCODE" }
    $result=Get-Content -LiteralPath "$Out\check.json" -Raw | ConvertFrom-Json
    if ($result.schema -cne 'vicity-diagnostic-result/2' -or $result.validated -or
        $result.definition_sha256 -ne $build.suite_sha256 -or $result.scenes.Count -ne 7) { throw 'wrong diagnostic result' }
}
Add-Type -AssemblyName System.Drawing
$sheet=New-Object Drawing.Bitmap 1664,2048
$graphics=[Drawing.Graphics]::FromImage($sheet)
$font=New-Object Drawing.Font 'Segoe UI',15
$brush=[Drawing.Brushes]::White
$graphics.Clear([Drawing.Color]::FromArgb(20,27,36))
$graphics.InterpolationMode=[Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
$rows=@()
try {
    for ($i=0;$i -lt 7;$i++) {
        $id=$manifest.scenes[$i].id
        $x=16+832*($i%2); $y=12+512*[int][math]::Floor($i/2)
        $metric=$null; $why=@()
        try {
            $path="$Run\s93-$id.json"
            if ((Get-FileHash -LiteralPath $path).Hash -ne $build."card_$id") { throw 'missing or changed card' }
            $card=Get-Content -LiteralPath $path -Raw | ConvertFrom-Json
            if ($card.label -cne $id) { throw 'wrong scene' }
            $why=@($card.issues)
            if (!$dry) {
                $row=$result.scenes[$i]
                if ($row.id -cne $id) { throw 'wrong scene order' }
                if ($row.status -ne 'diagnostic only' -or !$row.A) { $why+=@($row.reasons); $why+='excluded' }
                else { $metric=$row.A }
            }
            if (!$card.frames.Count -or $card.frames[0].name -cnotmatch '^frame-[0-9]+\.png$') { throw 'missing +10 picture' }
            $file="$Run\frames\$($card.frames[0].name)"
            if ((Get-FileHash -LiteralPath $file).Hash -ne $card.frames[0].sha256) { throw 'changed +10 picture' }
            $image=[Drawing.Image]::FromFile($file)
            try { $graphics.DrawImage($image,[int]$x,[int]$y,800,450) } finally { $image.Dispose() }
        } catch { $why+="$_" }
        $status=if ($why.Count) { $metric=$null; 'FAILED' } elseif ($dry) { 'dry' } else { 'diagnostic' }
        $rows+=[pscustomobject]@{scene=$id;status=$status;fps=$metric.average_fps;mean_ms=$metric.mean_ms
            p99_ms=$metric.p99_ms;max_ms=$metric.max_ms;reason=($why -join ' | ')}
        $graphics.DrawString("$id   +10 s   $status",$font,$brush,$x,($y+456))
    }
    $rows | Export-Csv -NoTypeInformation -Encoding UTF8 -LiteralPath "$Out\scenes.csv"
    $title=if ($dry) { 'Full7   /   unscored rehearsal' } else { 'Full7   /   mean FPS   /   diagnostic only' }
    $graphics.DrawString($title,$font,$brush,860,1560)
    $peak=($rows | Measure-Object fps -Maximum).Maximum
    for ($i=0;$i -lt 7;$i++) {
        $row=$rows[$i]; $y=1620+50*$i
        $graphics.DrawString($row.scene,$font,$brush,860,$y)
        $value=$row.status
        if ($row.fps) {
            $graphics.FillRectangle([Drawing.Brushes]::Turquoise,1040,($y+4),[int](460*$row.fps/$peak),20)
            $value='{0:F2}' -f $row.fps
        }
        $graphics.DrawString($value,$font,$brush,1520,$y)
    }
    $sheet.Save([IO.Path]::GetFullPath("$Out\full7.png"),[Drawing.Imaging.ImageFormat]::Png)
} finally { $font.Dispose(); $graphics.Dispose(); $sheet.Dispose() }
$rows | Format-Table
if ($rows.status -contains 'FAILED') { exit 2 }
