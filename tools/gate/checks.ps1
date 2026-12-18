# Pure checks shared with checks.test.ps1. Run them after capturing the frame
# window so parsing the evidence adds no work to the measured game.
function Test-GateRender([string]$Mode, [string[]]$Settings, [string[]]$Audit) {
    $expected = @{
        VICITY_FRAME_RATE = '0'
        'game.frame_generation' = 'off'
    }
    switch ($Mode) {
        'Native1440' {
            $sizes = @('2560x1440')
            $display = '2560x1440'
            $expected['VICITY_UPSCALER'] = 'off'
            $expected['game.scaling_mode'] = '1/1'
        }
        'Native1080' {
            $sizes = @('1920x1080')
            $display = '1920x1080'
            $expected['VICITY_UPSCALER'] = 'off'
            $expected['game.scaling_mode'] = '1/1'
        }
        'Fsr1440' {
            # The title can align the 75% render height up to 1088.
            $sizes = @('1920x1080', '1920x1088')
            $display = '2560x1440'
            $expected['VICITY_UPSCALER'] = 'fsr'
            $expected['VICITY_UPSCALER_SCALE'] = '0.75'
        }
        'Fsr4K' {
            $sizes = @('2560x1440')
            $display = '3840x2160'
            $expected['VICITY_UPSCALER'] = 'fsr'
            $expected['VICITY_UPSCALER_SCALE'] = '0.6667'
        }
        default { throw "Unknown render check $Mode" }
    }
    $expected['VICITY_RESOLUTION'] = $display
    $up = if ($Mode -in 'Native1080','Native1440') { 'false' } else { 'true' }
    $actual = @{}
    foreach ($line in $Settings) {
        if ($line -match '^(VICITY_\w+)=(.*)$') { $actual[$Matches[1]] = $Matches[2].Trim() }
        elseif ($line -match '^game: (\w+) = (.*)$') { $actual["game.$($Matches[1])"] = $Matches[2].Trim() }
    }
    foreach ($key in $expected.Keys) {
        if ($actual[$key] -ne $expected[$key]) {
            return @{ Error = "$Mode expected $key=$($expected[$key]), recorded '$($actual[$key])'" }
        }
    }

    # The engine logs each unique combination once. An unrelated small pass
    # can have the same output, so require a six-target draw with real colour
    # and depth resources. A mixture of incompatible six-target draws is
    # ambiguous and cannot establish one resolution for the comparison.
    $seen = $null
    foreach ($line in $Audit) {
        $clean = $line -replace "$([char]27)\[[0-9;]*[A-Za-z]", ''
        if ($clean -notmatch 'gpu::draw: scene audit: .* targets=6\b') { continue }
        if ($clean -notmatch 'viewport=(\d+x\d+) colour=Some\("(\d+x\d+)"\) depth=Some\("(\d+x\d+)"\) targets=6\b.* output=(\d+x\d+) host_upscaler=(true|false)\b') {
            return @{ Error = "$Mode six-target audit missing dimensions" }
        }
        $size = $Matches[1]
        if ($size -notin $sizes -or $Matches[2] -ne $size -or $Matches[3] -ne $size -or
            $Matches[4] -ne $display -or $Matches[5] -ne $up -or ($seen -and $size -ne $seen)) {
            return @{ Error = "$Mode inconsistent scene audit ($($Matches[0]))" }
        }
        $seen = $size
    }
    if (-not $seen) { return @{ Error = "$Mode missing six-target scene audit" } }
    return @{ Scene = "$seen to $display" }
}

# Counter order: idle, kernel (including idle), user, game kernel + user.
# All are in 100 ns units. Two queries on the same thread can be slightly
# skewed, so a busy game can account for a few ticks more than the system.
function Measure-GateOutsideCpu([long[]]$Before, [long[]]$After) {
    if ($Before.Count -ne 4 -or $After.Count -ne 4) { return $null }
    for ($i = 0; $i -lt 4; $i++) {
        if ($After[$i] -lt $Before[$i]) { return $null }
    }
    $all = ($After[1] - $Before[1]) + ($After[2] - $Before[2])
    if ($all -le 0) { return $null }
    $other = $all - ($After[0] - $Before[0]) - ($After[3] - $Before[3])
    return [Math]::Max(0.0, 100.0 * $other / $all)
}

# Best-effort attribution only. Protect against PID reuse, inaccessible
# processes and exits. No command lines, user names or executable paths.
function Get-GateProcessCpu([int]$GameId) {
    $snapshot=@{}
    try { $processes=[Diagnostics.Process]::GetProcesses() } catch { return $snapshot }
    foreach ($p in $processes) {
        try {
            if ($p.Id -eq 0 -or $p.Id -eq $GameId) { continue }
            $snapshot[$p.Id]=@{Name=$p.ProcessName; Start=$p.StartTime.Ticks; Ticks=$p.TotalProcessorTime.Ticks}
        } catch { } finally { $p.Dispose() }
    }
    $snapshot
}

function Get-GateTopCpu($Before,$After,[long]$Total) {
    if (!$Before -or $Total -le 0) { return }
    $rows=foreach ($id in $After.Keys) {
        $p=$After[$id]; $old=$Before[$id]
        if (!$old -or $old.Start -ne $p.Start -or $p.Ticks -le $old.Ticks) { continue }
        [pscustomobject]@{Name=$p.Name; Id=$id; Percent=[math]::Round(100.0*($p.Ticks-$old.Ticks)/$Total,3)}
    }
    $rows | Sort-Object Percent -Descending | Select-Object -First 5
}

function Get-GateCpuProblem($Samples, [int]$Limit) {
    if (-not $Samples.Count) { return 'no background CPU samples in measured segments' }
    $busy = 0.0
    foreach ($sample in $Samples) {
        if ($null -eq $sample.Percent) { return "missing background CPU counters in $($sample.Segment)" }
        if ($sample.From -eq 0 -or $sample.Percent -le $Limit) { $busy = 0.0 }
        if ($sample.Percent -gt $Limit) {
            $busy += $sample.Seconds
            if ($busy -ge 3.0) {
                return "CPU outside the game exceeded $Limit% for 3 s in $($sample.Segment)"
            }
        }
    }
}
