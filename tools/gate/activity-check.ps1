# Local preflight for an activity.wtf run. Passing only rules out the
# failures we can detect in the log. It does not certify external SDKs.
function Get-ActivityIssues([string[]]$Lines) {
    $text = $Lines -join [Environment]::NewLine
    if ($text -notmatch 'wait for every pipeline being made[^\r\n]*on=true') {
        'No evidence that the game waited for pending pipelines'
    }
    if ($text -match 'graphics pipelines use opt-in per-frame wait budget|smooth compiles \(VICITY_PIPELINE_SMOOTH=1\)|pipeline being made [1-9]') {
        'Optional compile-time draw skipping was enabled or observed'
    }
    if ($text -match 'pipeline: left out pipeline=|pipeline: unavailable at first request|render audit: dropped work|left-out pipeline dropped|left out by the AMD|pipeline could not be made [1-9]|not run by the layer in the last|compile-quarantine[^\r\n]*\bskipped=[1-9]') {
        'Pipeline exclusions or build failures need review'
    }
    if ($text -notmatch 'RT audit active: host top level built') {
        'Missing RT audit or no top-level structure built'
    }
    if ($text -match 'RT integrity:|dispatches are dropped|no heap slot shows a structure|host ray tracing,[^\r\n]*(?:\b(?:refused|no_memory|scratch_short)=[1-9]|\b[1-9]\d* spans refused)') {
        'Ray tracing incomplete or streamed triangle budget exceeded'
    }
    if ($text -match 'a wait for a memory value was not met at a present|still held a submission at a present|present refused:') {
        'Present bypassed or timed out on a queue dependency'
    }
    if ($text -match 'an indirect one dropped|DispatchMesh: groups exceed host limits|DispatchMeshX: indirect arguments could not be executed|VICITY_SHADER_LOOP_LIMIT: translated loops stop sooner') {
        'Mesh dispatch lost or a shorter shader loop limit selected'
    }
    if ($text -match 'DEVICE_(?:REMOVED|HUNG|RESET)|device removed:|0x887a000[567]|host GPU failure|panicked at|GPU crash detected') {
        'Device failure or panic invalidated the run'
    }
    if ($text -match 'gate\.measurement_error=\S') {
        'The gate reported an error during measurement'
    }
    if ($text -match 'presented with [0-9.]+ generated|VICITY_FRAME_GENERATION=(2|3|4)x|VICITY_XESS_FG=[2-4]') {
        'Use real frames only for this comparison'
    }
}

# Count exclusions separately from requests. A preload entry does not
# establish that the scene actually issued that draw. Both still fail.
function Get-ActivityEvidence([string[]]$Lines, [object[]]$Frames) {
    $inScene = @($Frames | Where-Object { $_.Segment })
    $outside = @($Frames | Where-Object { !$_.Segment })
    $excluded = @($Lines | Where-Object { $_ -match 'pipeline: left out pipeline=' })
    [pscustomobject]@{
        ExclusionRecords = $excluded.Count
        FirstUnavailableRequests = @($Lines -match 'pipeline: unavailable at first request').Count
        DroppedWorkWarnings = @($Lines -match 'render audit: dropped work').Count
        StreamBudget = 120000
        SegmentPeakTriangles = ($inScene | Measure-Object -Property Triangles -Maximum).Maximum
        SegmentOverBudget = @($inScene | Where-Object OverBudget).Count
        OutsideSegmentPeakTriangles = ($outside | Measure-Object -Property Triangles -Maximum).Maximum
        OutsideSegmentOverBudget = @($outside | Where-Object OverBudget).Count
    }
}

# The gate appends segment markers to the engine log after the run. Use UTC
# timestamps to match them, including the start and excluding the end.
function Get-ActivityStreamFrames([string[]]$Lines) {
    $bounds = @{}
    $ranges = @()
    foreach ($line in $Lines) {
        if ($line -match '^(\S+Z)\s+INFO gate\.ps1: segment (.+) (starts|ends)$') {
            $at = [DateTimeOffset]::Parse($Matches[1], [cultureinfo]::InvariantCulture)
            $name = $Matches[2]
            if ($Matches[3] -eq 'starts') { $bounds[$name] = $at }
            elseif ($bounds.ContainsKey($name)) {
                $ranges += [pscustomobject]@{Name=$name; Start=$bounds[$name]; End=$at}
                $bounds.Remove($name)
            }
        }
    }
    foreach ($line in $Lines) {
        if ($line -match '^(\S+Z)\s+.*RT (?:audit: submitted streamed triangles|integrity: stream budget exceeded)\s+frame=(\d+) triangles=(\d+)') {
            $at = [DateTimeOffset]::Parse($Matches[1], [cultureinfo]::InvariantCulture)
            $segment = ''
            foreach ($range in $ranges) {
                if ($at -ge $range.Start -and $at -lt $range.End) { $segment = $range.Name; break }
            }
            $triangles = [uint64]$Matches[3]
            [pscustomobject]@{UTC=$Matches[1]; Frame=[uint64]$Matches[2]; Triangles=$triangles;
                OverBudget=($triangles -gt 120000); Segment=$segment}
        }
    }
}
