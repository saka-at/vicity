# Offline only. Load gate functions without evaluating its command line or launch path.
param([string]$Action,[string]$FromTrace,[switch]$ProvenOnly,[switch]$CameraProbe,[string]$Scene,[string]$Points,[string]$Job,[string]$A,[string]$B,[string]$Cache,
    [string]$SeedSha,[string]$SaveSha,[string]$ReporterSha,[string]$Lane='warm',
    [string]$Size='Full7',[int]$Pairs=1,[switch]$Repeat,[switch]$Shot,
    [string]$Lab,[string]$GateRoot="$env:LOCALAPPDATA\vicity\vicity-gate",
    [ValidatePattern('^[a-zA-Z0-9_-]*$')][string]$LabelPrefix='')
$ErrorActionPreference='Stop'
$Here=$PSScriptRoot
$LaneFile="$Here\suite-lane.local.json"
$Inv=[cultureinfo]::InvariantCulture
$reporter=[IO.Path]::GetFullPath("$Here\..\vicity-gate.exe")
$root93="$Here\scenarios\suite-v1"
$tokens=$errors=$null
$ast=[Management.Automation.Language.Parser]::ParseFile("$Here\gate.ps1",[ref]$tokens,[ref]$errors)
if ($errors) { throw "$errors" }
foreach ($node in $ast.EndBlock.Statements) {
    if ($node -is [Management.Automation.Language.FunctionDefinitionAst] -or
        ($node -is [Management.Automation.Language.AssignmentStatementAst] -and $node.Left.Extent.Text -in '$Buttons','$Weathers')) {
        . ([scriptblock]::Create($node.Extent.Text))
    }
}
. "$Here\activity-check.ps1"
function New-Matrix($config) {
    $c=$config
    if ($c.size -cnotin 'Smoke3','Full7' -or $c.lane -cnotin 'warm','cold' -or $c.pairs -notin (1..20) -or
        $c.name -cnotmatch '^[A-Za-z0-9_-]+$') { throw 'invalid matrix' }
    foreach ($path in $Here,$c.a,$c.b,$c.cache,$Job) {
        if ($path -notmatch '^[A-Za-z]:\\[a-zA-Z0-9_~.\\-]+$') { throw "absolute simple path required ($path)" }
    }
    foreach ($hash in $c.seed,$c.save,$c.reporter) {
        if ($hash -notmatch '^[a-f0-9]{64}$' -or !$hash) { throw 'need seed, save and reporter hashes' }
    }
    if ($c.shot -isnot [bool] -or $c.repeat -isnot [bool]) { throw 'declare shot and repeat' }
    $policy=Read-SuiteLane $LaneFile
    $switches=($policy.More.Keys | ForEach-Object { "$_=$($policy.More[$_].Replace(',',';'))" }) -join ','
    $folders=@{}
    foreach ($engine in $c.a,$c.b) {
        if ($folders.ContainsKey($engine)) { continue }
        if (![Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($engine)).Contains('Present did not plainly succeed')) {
            throw "build cannot report Present outcome (missing 'Present did not plainly succeed' in $engine)"
        }
        $folders[$engine]=Get-SuiteReplacement $policy $engine
    }
    $m=Get-SuiteManifest $root93
    $count=if ($c.size -eq 'Smoke3') { 3 } else { 7 }
    $rows=@()
    for ($i=0;$i -lt $count;$i++) {
        $id=$m.scenes[$i].id
        $path="$root93\$id.scenario"
        $sc=Read-Scenario $path
        $null=Get-SuiteRoute $m $root93 $path $sc $policy
        for ($pair=1;$pair -le $c.pairs;$pair++) {
            $order=if (($i+$pair)%2) { 'AB' } else { 'BA' }
            foreach ($side in $order.ToCharArray()) {
                $exe=$c."$side"
                $label="$($c.name)-$($c.lane)-first-$pair-$side-$id"
                $line="$label|$exe|native1440|off|$switches|$($folders[$exe])|$path|$($c.cache)"
                if ($c.shot) { $line+='|shot' }
                $rows+=[ordered]@{label=$label;pair=$pair;side="$side";id=$id;scenario=$sc.Sha;line=$line}
            }
        }
    }
    if ((Get-Sha256 $reporter) -ne $c.reporter -or
        ![Text.Encoding]::ASCII.GetString([IO.File]::ReadAllBytes($reporter)).Contains('vicity-eligibility/2')) { throw 'reporter digest or eligibility v2' }
    $builds=[ordered]@{A=Get-Sha256 $c.a; B=Get-Sha256 $c.b}
    if (!$builds.A -or !$builds.B -or (($builds.A -eq $builds.B) -ne $c.repeat)) { throw 'missing build or wrong A/A declaration' }
    $hashes="gate=$(Get-Sha256 "$Here\gate.ps1") script=$(Get-Sha256 "$Here\suite-world.luau") routes=$(Get-Sha256 "$root93\routes.json") reporter=$(Get-Sha256 $reporter)"
    [ordered]@{validated=$false;config=$c;hashes=$hashes;builds=$builds
        lane_sha256=$policy.Sha;replacement_sha256=$policy.Replacement;visit='first';rows=$rows}
}
function Assert-Terminal($s,$runner,$err,$batch,$row,$dir) {
    if ($s.verdict -cne 'PASS' -or $s.exit.code -cne '0x00000000' -or $s.exit.requested_by_gate -ne $true -or
        $s.exit.killed -or $s.exit.ended_by_itself -or $s.settings.'gate.measurement_error') { throw "gate/engine exit $($s.verdict) $($s.reasons)" }
    if ($err.Trim() -or $runner.TrimEnd() -notmatch ("(?m)^gate: "+[regex]::Escape($dir)+"\r?\nexit 0\z") -or
        $runner -match 'RESTORE FAILED|ownership lost') { throw 'runner exit or restoration' }
    $name=[regex]::Escape([IO.Path]::GetFileName($dir))
    if (@($batch -match (" starting "+[regex]::Escape($row.line)+'$')).Count -ne 1 -or
        @($batch -match " done $($row.label) exit=0 PASS .* dir=$name$").Count -ne 1 -or
        @($batch -match ' batch start ').Count -ne 1 -or $batch[-2] -notmatch ' game lock released$' -or
        $batch[-1] -notmatch ' batch end$' -or
        ($batch -match 'STOP file|stopped|duplicate label|failed|ownership lost|batch error|unexpected exit|not ours|refused')) { throw 'batch incomplete or unsafe' }
}
function Assert-Checkpoint($entry,$index,$point,$speed) {
    if ((Get-SuiteDistance $entry.pins[$index] $point) -gt $entry.radius_m) {
        $travel=[math]::Round($speed*0.5,2)
        throw "missed checkpoint $index (receipt time, possible sampling artefact if speed x 0.5 s = $travel m approaches or exceeds radius $($entry.radius_m) m)"
    }
}
function Assert-Trace($trace,$nonce,$entry,$start,$end) {
    $last=$null; $index=0; $events=@(); $actor=$identity=$null
    $weather=@{}
    $name=if ($entry.id -eq 'wet-night') { 'RAIN' } else { 'CLEAR' }
    $tracking=$false
    $handle=$firstPose=$null
    $needsAxis=$entry.kind -in 'drive','boat' -and !$entry.task
    $axisSeen=$resetSeen=$false
    foreach ($frame in (Read-SuiteFrames $trace $nonce)) {
        if ($frame.event -eq 'world_done') { Assert-SuiteLoad $frame.detail }
        if ($frame.event -eq 'view_ready') {
            $request=Read-SuiteRequest $frame.detail
            if ($request.applied -ne '1' -or $request.verified -ne '1' -or ($request.scripted -eq '1') -ne ($entry.kind -in 'on-foot','flyover')) {
                throw 'missing camera application or verification'
            }
        }
        if ($frame.event -ne 'sample') { $events+=$frame.event; continue }
        $at=$frame.at; $fields=$frame.fields; $v=$frame.view; $s=$frame.surface
        if ($needsAxis -and $at -ge $start -and $s.rt -ne '?') {
            if ($at -lt $start.AddSeconds(1) -and [double]$s.rt -gt 0) { $axisSeen=$true }
            if ($at -gt $end -and [double]$s.rt -eq 0) { $resetSeen=$true }
        }
        if ($index -lt 4 -and ($tracking -or $v.tracking -eq '1' -or $at -ge $start)) {
            $tracking=$true
            Add-SuiteWeather $weather $name $v
            if ($weather[$name].invalid) { throw 'weather identity' }
        }
        if ($at -lt $start -or $index -eq 4) { continue }
        if ($last -and ($at-$last).TotalMilliseconds -gt 500) { throw 'sample gap' }
        $last=$at
        if (!$fields.actor -or $fields.actor -eq 'unknown' -or ($actor -and $fields.actor -ne $actor)) { throw 'actor lost' }
        $actor=$fields.actor
        if ($s.id -eq 'unknown' -or ($identity -and $s.id -cne $identity)) { throw 'actor identity changed' }
        $identity=$s.id
        if ($s.interior -ne '0' -or $s.loaded -ne '1' -or $s.water -ne '0' -or $s.oncar -ne '0' -or
            ($entry.kind -eq 'on-foot' -and ($s.ground -eq '?' -or [math]::Abs([double]$fields.z-[double]$s.ground) -gt 2)) -or
            ($entry.kind -in 'drive','boat' -and $s.snap -ne '1') -or ($entry.kind -eq 'drive' -and ($s.boat -ne '0' -or $s.car -ne '1')) -or
            ($entry.kind -eq 'boat' -and $s.boat -ne '1')) { throw 'interior, surface or load state' }
        if (!(Test-SuiteRain $v $name) -or $v.paused -ne '1' -or
            '?' -in $fields.hour,$fields.minute -or ([int]$fields.hour*60+[int]$fields.minute) -ne $entry.minute_of_day) { throw 'weather or clock' }
        if ($entry.kind -in 'boat','drive' -and ($actor -ne 'vehicle' -or $s.seat -ne '-1' -or $fields.driver -ne '1' -or
            $fields.model -cne $entry.model)) { throw 'seat/model lost' }
        if ($entry.kind -in 'on-foot','flyover' -and $actor -ne 'ped') { throw 'unexpected vehicle' }
        $speed=ConvertTo-Number $fields.speed 0 1000 'speed'
        $yaw=ConvertTo-Number $fields.yaw 0 360 'yaw'
        $expected=[double]$entry.camera[0]
        if ($entry.kind -in 'drive','boat') { $expected+=$yaw-$entry.heading_deg }
        if ($entry.kind -in 'on-foot','flyover') {
            if ($null -eq $handle) { $handle=$s.cam }
            if (!(Test-SuiteHeldCamera $frame $handle ($entry.kind -eq 'flyover') $request)) { throw 'camera handle, rendering or origin' }
            if ($entry.kind -eq 'on-foot') {
                $current=Get-SuitePose $frame
                if (!$firstPose) { $firstPose=$current }
                if ($firstPose -cne $current) { throw 'camera drift' }
            }
        }
        if (!(Test-SuiteCamera $v $expected $entry.camera[1] $entry.camera[2] ($entry.kind -eq 'flyover'))) { throw 'camera drift' }
        $xyz=@(foreach ($k in 'x','y','z') { ConvertTo-Number $fields[$k] -100000 100000 $k })
        if ($entry.kind -eq 'on-foot') { Assert-Checkpoint $entry 0 $xyz $speed }
        $target=if ($index -eq 3) { $end } else { $start.AddSeconds(10*$index) }
        $offset=($at-$target).TotalMilliseconds
        if ($offset -gt 500) { throw "late checkpoint $index" }
        if ($offset -ge 0) {
            Assert-Checkpoint $entry $index $xyz $speed
            if ([math]::Abs(($yaw-$entry.headings_deg[$index]+540)%360-180) -gt 5) { throw "heading at checkpoint $index" }
            $index++
        }
    }
    if ($needsAxis -and (!$entry.control_hash -or !$axisSeen -or !$resetSeen)) { throw 'missing positive or neutral control response' }
    if ($index -ne 4 -or ($events -join ',') -cne 'setup,world_done,view_ready,motion_ready,release') { throw 'incomplete trace' }
}
function Assert-Window($s,$id,$lines,$trace,$entry) {
    $e=$s.board.eligibility; $span=$e.segments[0]; $g=$s.segments[0]
    if ($e.schema -ne 'vicity-eligibility/2' -or $e.confidence -ne 'row' -or $e.segments.Count -ne 1 -or
        $span.name -cne $id -or $s.segments.Count -ne 1 -or $g.name -cne $id -or !$g.end -or $g.world_step -ne 'confirmed' -or
        $span.duration_ms -lt 30000 -or $span.duration_ms -ge 30500 -or $span.scored_us -lt 27000000 -or
        !$span.intervals.Count -or $s.board.figures.rows_left_out -ne 0) { throw 'world, duration or exact coverage' }
    $start=[DateTimeOffset]::Parse($g.start,$Inv); $end=[DateTimeOffset]::Parse($g.end,$Inv)
    $ready=@($lines -match ' INFO gate.ps1: route ready:')
    if ($ready.Count -ne 1 -or $ready[0] -notmatch "^(\S+Z)\s+INFO gate.ps1: route ready: $id run=([a-f0-9]{32}) ") { throw 'missing or duplicate ready' }
    $nonce=$Matches[2]
    if ([DateTimeOffset]::Parse($Matches[1],$Inv) -ge $start.AddMilliseconds([math]::Min(0.0,[double]$span.intervals[0][0]))) { throw 'ready after exposure' }
    # The engine reports each non-S_OK code only once per process. Even a
    # boot warning can mask a repeat. Use the unrounded end marker, inclusive.
    $from=@($lines -match " INFO gate.ps1: segment $id starts$")
    $to=@($lines -match " INFO gate.ps1: segment $id ends$")
    if ($from.Count -ne 1 -or $to.Count -ne 1) { throw 'missing or duplicate segment markers' }
    $realStart=[DateTimeOffset]::Parse($from[0].Split(' ')[0],$Inv)
    $realEnd=[DateTimeOffset]::Parse($to[0].Split(' ')[0],$Inv)
    if ([Math]::Abs(($start-$realStart).TotalMilliseconds) -gt 1 -or [Math]::Abs(($end-$realEnd).TotalMilliseconds) -gt 1) { throw 'marker drift' }
    foreach ($line in ($lines -match 'Present did not plainly succeed')) {
        $at=[DateTimeOffset]::Parse($line.Split(' ')[0],$Inv)
        if ($at -le $realEnd) { throw 'Present did not plainly succeed by segment end (engine say-once per result code can hide repeats)' }
    }
    Assert-Trace $trace $nonce $entry $start $end
    $issues=@(Get-ActivityIssues $lines)
    if ($issues.Count) { throw ($issues -join ' | ') }
    $total=0L
    foreach ($f in (Get-ActivityStreamFrames $lines)) {
        if ($f.OverBudget) { throw 'stream budget exceeded' }
        $ms=([DateTimeOffset]::Parse($f.UTC,$Inv)-$start).TotalMilliseconds
        foreach ($interval in $span.intervals) {
            if ($interval[2] -and $ms -ge $interval[0] -and $ms -lt $interval[1]) { $total+=$f.Triangles; break }
        }
    }
    if (!$total) { throw 'no observed streamed work' }
    $total
}
function Get-Arm($plan,$row,$dest,$batch,$entry) {
    $label=$row.label; $id=$row.id; $side=$row.side
    $arm=@{why=@();dir=$dest;side=$side}
    try {
        $runLabel="$LabelPrefix$label"
        $dirs=@(Get-ChildItem -LiteralPath $GateRoot -Directory -Filter "*-$runLabel" | Where-Object Name -Match "^\d{8}-\d{6}-$runLabel$")
        if ($dirs.Count -ne 1) { throw "expected one directory, found $($dirs.Count)" }
        $dir=$dirs[0].FullName
        New-Item -ItemType Directory -Path $dest -ErrorAction Stop | Out-Null
        foreach ($f in (Get-ChildItem -LiteralPath $dir -File)) { Copy-Item -LiteralPath $f.FullName -Destination $dest }
        $s=Get-Content -Raw -LiteralPath "$dest\summary.json" | ConvertFrom-Json
        $build=$s.identity.build
        foreach ($key in 'lane_sha256','replacement_sha256') {
            if ($build.$key -isnot [string] -or $build.$key -cne $plan.$key) { throw "missing or different build $key" }
        }
        if ($s.identity.label -cne $runLabel -or $s.identity.scenario -cne "s93-v1-$id" -or
            $build.vicity_sha256 -ne $plan.builds.$side -or $build.input -ne "scenario:$($row.scenario)" -or
            $build.save -ne $plan.config.save -or $build.title_sha256 -notmatch '^[a-f0-9]{64}$' -or
            $build.launcher_sha256 -notmatch '^[a-f0-9]{64}$' -or $s.adapter.name -ne 'AMD Radeon RX 9070 XT') { throw 'run identity mismatch' }
        $arm.summary=$s
        if (!$s.start -or $null -eq $s.psobject.Properties['person_input']) { throw 'missing run start or input evidence' }
        $settings=foreach ($k in ($s.settings.psobject.Properties.Name | Sort-Object)) {
            if ($k -notin 'VICITY_INPUT_LIVE','VICITY_INPUT_SCRIPT','VICITY_CAPTURE','VICITY_INPUT_RECORD','VICITY_GATE_SETTINGS') { "$k=$($s.settings.$k)" }
        }
        $arm.shared="$($build.title_sha256)|$($build.launcher_sha256)|$($settings -join '|')"
        foreach ($file in "$label.log","$label.err","$($plan.config.name).batch.log") {
            Copy-Item -LiteralPath "$Lab\logs\$file" -Destination $dest
        }
        Assert-Terminal $s ([IO.File]::ReadAllText("$dest\$label.log")) ([IO.File]::ReadAllText("$dest\$label.err")) $batch $row $dir
        foreach ($file in 'vicity.log','gate-lines.txt','s93-source.log','settings.txt','background-cpu.json','input-live.txt','s93.log','perf.csv','suite.luau') {
            if (!(Get-Item -LiteralPath "$dest\$file").Length) { throw "missing $file" }
        }
        Assert-SuiteQuality ([IO.File]::ReadAllLines("$dest\settings.txt")) $row.line.Split('|')[5]
        $lines=[IO.File]::ReadAllLines("$dest\vicity.log") -replace "$([char]27)\[[0-9;]*[A-Za-z]", ''
        if (!($lines -like "* INFO gate.ps1: suite hashes $($plan.hashes)") -or !($lines -match 'measurement ends at .*: the scenario is done$') -or
            !($lines -match 'pad parsed=\d+ consumption=unknown') -or ($lines -match 'gate.ps1: (killed|timeout|person input|pad step not written)') -or
            $s.person_input -or $s.settings.'gate.pictures' -ne 'off' -or $s.settings.'gate.audited_scene' -ne '2560x1440 to 2560x1440' -or
            $s.settings.VICITY_CACHE_DIR -ne $plan.config.cache -or $s.settings.'gate.max_background_cpu_percent' -ne '12') { throw 'interference, provenance or measurement settings' }
        $arm.terminal=$true
        $arm.stream=Assert-Window $s $id $lines ([IO.File]::ReadAllLines("$dest\s93.log")) $entry
    } catch { $arm.why+="$side $_" }
    $arm
}
function Invoke-Pair($a,$b,$output,$repeat) {
    $argv=@('compare',"$a\summary.json","$b\summary.json")
    if (!$repeat) { $argv+=@('--intended','build') }
    & $reporter @argv --json "$output.json" | Set-Content -LiteralPath "$output.txt"
    $code=$LASTEXITCODE
    if ($code -notin 0,2) { throw "compare exit $code" }
    $result=Get-Content -Raw -LiteralPath "$output.json" | ConvertFrom-Json
    if ($result.schema -ne 'vicity-gate-compare/1' -or $result.refused -ne ($code -eq 2)) { throw 'bad compare output' }
    $result
}
function Get-Figures($arm) {
    $f=$arm.summary.board.figures
    if (!$f) { return }
    $values=@($f.fps.average,$f.frame_ms.p99,$f.over_50_ms_per_minute,$f.over_100_ms_per_minute,$f.frame_ms.longest)
    foreach ($v in $values) {
        # Only finite JSON numbers. PowerShell arithmetic coerces null to zero.
        if ($v -isnot [int] -and $v -isnot [long] -and $v -isnot [double] -and $v -isnot [decimal]) { return }
        if ([double]::IsNaN($v) -or [double]::IsInfinity($v)) { return }
    }
    $values
}
function Collect-Matrix($plan) {
    $c=$plan.config
    $path="$Job\$($c.lane)\first"
    if ((Test-Path -LiteralPath $path) -or (Test-Path -LiteralPath "$Job\results.jsonl")) { throw 'archive already exists' }
    $batch=@(Get-Content -LiteralPath "$Lab\logs\$($c.name).batch.log" -ErrorAction SilentlyContinue)
    $m=Get-SuiteManifest $root93
    $arms=@{}
    foreach ($row in $plan.rows) {
        $key="$($row.pair)\$($row.side)\$($row.id)"
        $arms[$key]=Get-Arm $plan $row "$path\$key" $batch ($m.scenes | Where-Object id -eq $row.id)
    }
    $shared=@($arms.Values | ForEach-Object { if ($_.shared) { $_.shared } } | Sort-Object -Unique)
    $starts=@($arms.Values | ForEach-Object { if ($_.summary) { $_.summary.start } })
    $usable=0; $errorCode=0
    $rows=@($plan.rows | Where-Object side -eq A)
    $status="diagnostic only / validated=false / tested 0 of $($rows.Count)"
    Write-Host $status
    Write-Host 'A, B and B-A in order of average fps, p99 ms, >50/min, >100/min, max ms. Trace uses receipt time. Camera and environment sampled. Per-command delivery and stream coverage unknown.'
    foreach ($row in $rows) {
        $p=$row.pair; $id=$row.id
        $left=$arms["$p\A\$id"]; $right=$arms["$p\B\$id"]
        $why=$left.why+$right.why
        if ($shared.Count -gt 1) { $why+='mixed settings/title/launcher' }
        if ($starts.Count -ne @($starts | Sort-Object -Unique).Count) { $why+='duplicate starts' }
        if ($c.shot) { $why+='visual only' }
        $observed=!$why.Count
        $admitted=$false; $notes=@()
        if ($left.summary -and $right.summary -and !$c.shot) {
            try {
                $outcome=Invoke-Pair $left.dir $right.dir "$path\$p\$id.diagnostic-only" $c.repeat
                $admitted=($outcome.comparable -eq $true -and !$outcome.refused -and $left.terminal -and $right.terminal)
                if ($outcome.refused) { $why+="comparison refused $($outcome.reasons)" }
                $notes=@($outcome.notes)+@($outcome.warnings)
            } catch { $why+="tool failure $_"; $errorCode=1 }
        }
        $x=@(Get-Figures $left); $y=@(Get-Figures $right); $delta=@()
        if ($x.Count -ne 5) { $why+='A missing or non-numeric figures' }
        if ($y.Count -ne 5) { $why+='B missing or non-numeric figures' }
        if ($observed -and $admitted -and $x.Count -eq 5 -and $y.Count -eq 5) {
            $delta=@(0..4 | ForEach-Object { [math]::Round($y[$_]-$x[$_],3) })
            $usable++
        }
        $data=[ordered]@{scene=$id;lane=$c.lane;visit='first';pair=$p;A=$x;B=$y;'B-A'=$delta;gate_admitted=$admitted
            route_observed=$observed;reasons=$why;notes=$notes;stream_estimate=@($left.stream,$right.stream);status=$status;validated=$false}
        $json=$data | ConvertTo-Json -Compress -Depth 6
        [IO.File]::AppendAllText("$Job\results.jsonl",$json+[Environment]::NewLine)
        Write-Host $json
    }
    Write-Host "usable diagnostic pairs $usable of $($rows.Count)"
    if ($errorCode) { return 1 }
    if ($usable -ne $rows.Count) { return 2 }
    return 0
}
# The caller selects an existing workspace. Check each component before
# following it so a junction cannot redirect either the CSV or the output.
function Assert-SurveyPath([string]$path,[string]$workspace,[switch]$New) {
    foreach ($p in $workspace,$path) {
        if ($p -cnotmatch '^[A-Za-z]:\\[A-Za-z0-9_~.-]+(?:\\[A-Za-z0-9_~.-]+)*\z' -or
            $p -match '\.(\\|\z)|\\(con|prn|aux|nul|com\d|lpt\d)(\.|\\|\z)' -or
            [IO.Path]::GetFullPath($p) -ne $p) { throw "absolute simple survey path required ($p)" }
    }
    if (!$path.StartsWith("$workspace\",[StringComparison]::OrdinalIgnoreCase)) { throw 'outside survey workspace' }
    $current=$path.Substring(0,3)
    foreach ($part in $path.Substring(3).Split('\')) {
        $current=[IO.Path]::Combine($current,$part)
        if ($current -eq $path -and $New) {
            if (Test-Path -LiteralPath $current) { throw 'survey job already exists' }
            return
        }
        $item=Get-Item -LiteralPath $current -Force -ErrorAction Stop
        if ($item.Attributes -band [IO.FileAttributes]::ReparsePoint) { throw 'survey link refused' }
        if ($item.PSIsContainer -ne ($current -ne $path)) { throw 'invalid survey path type' }
    }
}
function New-SuiteSurvey($points,$job,[string]$workspace=$PWD.Path,[switch]$ProvenOnly,[switch]$CameraProbe) {
    Assert-SurveyPath $points $workspace
    Assert-SurveyPath $job $workspace -New
    $rows=@(Import-Csv -LiteralPath $points)
    if ($CameraProbe -and $ProvenOnly) { throw 'camera survey incompatible with ProvenOnly' }
    $header='x,y,z,heading,time,weather,label'
    if ($CameraProbe) { $header+=',settle' }
    if (!$rows.Count -or $rows.Count -gt 20 -or ($rows[0].PSObject.Properties.Name -join ',') -cne $header) { throw "expected 1..20 points with $header" }
    $lines=@(if ($ProvenOnly) { 'name s93-scout-proven-survey' } elseif ($CameraProbe) { 'name s93-scout-camera-survey' } else { 'name s93-scout-survey' })
    foreach ($line in (Get-Content -LiteralPath "$root93\house.scenario")) {
        if ($line -like 'segment *') { break }
        if ($line -notlike 'name *') { $lines+=$line }
    }
    $seen=@{}; $firstPoint=$null
    foreach ($r in $rows) {
        if ($r.label -cnotmatch '^[a-z0-9-]{1,32}\z' -or $seen[$r.label] -or $r.weather -cnotin $Weathers -or
            $r.time -cnotmatch '^([01]\d|2[0-3]):([0-5]\d)\z') { throw "invalid survey point $($r.label)" }
        $hm=$r.time.Split(':')
        $seen[$r.label]=$true
        $coords=foreach ($key in 'x','y','z','heading') {
            if ($key -eq 'z' -and !$ProvenOnly -and $r.z -in '','?') { '0'; continue }
            $bound=if ($key -eq 'heading') { 360 } else { 100000 }
            (ConvertTo-Number $r.$key (-$bound) $bound $key).ToString($Inv)
        }
        $settle=if ($r.weather -in 'RAIN','THUNDER') { 30 } else { 10 }
        if ($CameraProbe) {
            if (!$firstPoint) { $firstPoint=$coords -join ' ' }
            $minimum=if (($coords -join ' ') -ceq $firstPoint) { 30 } else { 10 }
            $settle=(ConvertTo-Number $r.settle $minimum 120 'settle').ToString($Inv)
        }
        $lines+=@("segment $($r.label) 30","teleport $($coords -join ' ')","time $($hm[0]) $($hm[1])","weather $($r.weather)","settle $settle")
    }
    New-Item -ItemType Directory -Path $job | Out-Null
    $lines | Set-Content -LiteralPath "$job\survey.scenario" -Encoding ascii
    Write-Host "diagnostic only / validated=false / $job\survey.scenario"
}
# Print observations even for an incomplete probe, but never offer spawn,
# mixed readings, or discontinuous visits as two-sided control evidence.
function Get-SuiteGetters($folder) {
    if (!$folder) { throw 'supply -FromTrace run folder' }
    $columns=[ordered]@{
        camera='x','y','z','roll','enabled','game','idle','gyaw','gpitch','gfov'
        view='yaw','pitch','fov','active','prev','next','frozen','rain','wet','paused'
        surface='scene','cam','interior','water','oncar','boat','car','seat','ground','snap','loaded','rt'
        sample='x','y','z','yaw','speed','hour','minute','driver','model'
    }
    $values=[ordered]@{}
    $controls=[ordered]@{}
    foreach ($event in $columns.Keys) {
        foreach ($field in $columns[$event]) { $values["$event.$field"]=@{} }
    }
    $recorded=(Get-SuiteManifest $root93).'getters-confirmed'
    $source=Join-Path $folder 's93-source.log'
    $lines=Get-Content -LiteralPath (Join-Path $folder 's93.log')
    $weather=@{}
    foreach ($line in $lines) {
        if ($line -cnotmatch '^\S+Z S93 run=[a-f0-9]{32} ') { throw 'invalid trace header' }
    }
    $groups=@($lines | Group-Object { $_.Split(' ')[2].Substring(4) })
    if (!$groups.Count) { throw 'empty trace' }
    $binary='enabled','game','idle','scene','interior','water','oncar','active','frozen','paused','boat','car','snap','loaded','driver','rain','wet','speed','rt'
    foreach ($group in $groups) {
        $run=$group.Name
        $visit=@{}
        $legacy=[bool]($group.Group -match ' created_cam=unknown camera=unknown')
        try {
            $frames=@(Read-SuiteFrames $group.Group $run -Scout -ProvenOnly:$legacy)
            $complete=(($frames.event -ne 'sample') -join ',') -eq 'setup,world_done,view_ready,motion_ready,release'
        } catch {
            Write-Warning "$run incomplete evidence - $_"
            $complete=$false
        }
        $observations=$group.Group
        if (!$complete -and (Test-Path -LiteralPath $source -PathType Leaf)) {
            # A host drop stops gate capture. Recover diagnostics only.
            $observations=@($observations)+@(Get-Content -LiteralPath $source | Where-Object { $_.Contains("S93 run=$run ") })
        }
        $live=$false
        foreach ($line in $observations) {
            if ($line -match ' event=motion_ready(?: |$)') { $live=$true; continue }
            if ($line -cnotmatch ' event=(camera|view|sample|surface)( .+)$') { continue }
            $event=$Matches[1]; $detail=$Matches[2]
            $obs=if ($event -eq 'sample') { Read-SuiteSample $detail -Scout -ProvenOnly:$legacy }
                else { Read-SuiteObservation $event $detail }
            if ($event -eq 'view' -and $obs.weather -and $obs.tracking -eq '1') {
                Add-SuiteWeather $weather $obs.weather $obs
                if (!$complete) { $weather[$obs.weather].invalid=$true }
            }
            foreach ($field in $columns[$event]) {
                $value=$obs[$field]
                if ($null -eq $value) { continue }
                $key="$event.$field"
                if ($value -notin '?','unknown') { $values[$key][$value]=$true }
                if ($complete -and $live) {
                    if (!$visit[$key]) { $visit[$key]=@{} }
                    if ($key -eq 'view.rain' -and $value -ne '?' -and [double]$value -gt 0) {
                        # Preserve the amounts above, group by sign for the control.
                        $value='1'
                    }
                    $visit[$key][$value]=$true
                }
            }
        }
        foreach ($key in $visit.Keys) {
            if ($visit[$key].Count -ne 1) { continue }
            $value=@($visit[$key].Keys)[0]
            $field=$key.Split('.')[1]
            if ($field -notin $binary -or
                $value -in '?','unknown' -or [double]$value -lt 0 -or ($field -eq 'interior' -and [long]$value -gt 2147483647)) { continue }
            $side=if ([double]$value -eq 0) { 'negative' } else { 'positive' }
            if ($field -in 'interior','oncar','water' -and $recorded.$field.$side.run -ceq $run -and
                $recorded.$field.$side.value -eq [int]$value) { "$field $side matches recorded value and run $run" }
            if (!$controls[$key]) { $controls[$key]=[ordered]@{negative=$null;positive=$null} }
            if (!$controls[$key][$side]) {
                $number=if ($field -in 'interior','water','oncar') { [int]$value } else { [double]$value }
                $controls[$key][$side]=[ordered]@{run=$run;value=$number}
            }
        }
    }
    foreach ($name in ($weather.Keys | Sort-Object)) {
        $row=$weather[$name]
        $ids=($row.values.Keys | Sort-Object) -join ','
        if (!$ids) { $ids='unavailable' }
        "weather $name -> $ids consistent=$(!$row.invalid)"
    }
    foreach ($key in $values.Keys) {
        $seen=($values[$key].Keys | Sort-Object) -join ','
        if (!$seen) { $seen='unavailable' }
        $pair=$controls[$key]
        $both=if ($key.Split('.')[1] -in $binary) { [bool]($pair.negative -and $pair.positive) } else { 'n/a' }
        "$key values=$seen both=$both negative=$($pair.negative.run) positive=$($pair.positive.run)"
    }
    $record=[ordered]@{}
    foreach ($field in 'interior','water','oncar') {
        $record[$field]=$controls["surface.$field"]
        if (!$record[$field]) { $record[$field]=[ordered]@{negative=$null;positive=$null} }
    }
    "Candidate only - verify visits against pictures before recording"
    @{ 'getters-confirmed'=$record } | ConvertTo-Json -Depth 5 -Compress
}
if ($MyInvocation.InvocationName -eq '.') { return }
try {
    if ($ProvenOnly -and $Action -ne 'Scout') { throw 'ProvenOnly requires Scout' }
    if ($CameraProbe -and $Action -ne 'Scout') { throw 'CameraProbe requires Scout' }
    if ($Action -eq 'Getters') {
        $readings=@(Get-SuiteGetters $FromTrace)
        $readings
        if ($readings -match '^weather .* consistent=False$') { exit 2 }
        exit 0
    }
    if ($Action -eq 'Check') {
        if ($Scene -ceq 'full7') {
            $root="$Here\scenarios\suite-v2"
            $manifest=Get-Content -LiteralPath "$root\routes.json" -Raw | ConvertFrom-Json
            $path="$root\full7.scenario"
            $r=Get-SuiteRoute $manifest $root $path (Read-Scenario $path) (Read-SuiteLane $LaneFile)
            if (!$r.Full7 -or $r.Dry) { throw 'expected timed Full7' }
            Write-Host "diagnostic only / validated=false / Full7 definition $($r.Definition)"
            exit 0
        }
        $manifest=Get-SuiteManifest $root93
        if ($Scene -cnotin $manifest.scenes.id) { throw 'supply -Scene with one of the seven IDs' }
        $path="$root93\$Scene.scenario"
        $null=Get-SuiteRoute $manifest $root93 $path (Read-Scenario $path) (Read-SuiteLane $LaneFile) -Single
        Write-Host "diagnostic only / validated=false / $Scene definition complete"
        exit 0
    }
    if (!$Job) { throw 'supply -Job absolute new directory' }
    if ($Action -eq 'Scout') {
        if (!$Lab) { $Lab=$PWD.Path }
        New-SuiteSurvey $Points $Job $Lab -ProvenOnly:$ProvenOnly -CameraProbe:$CameraProbe
        exit 0
    }
    $name=Split-Path -Leaf $Job
    if ($Action -eq 'Plan') {
        $c=[ordered]@{name=$name;a=$A;b=$B;cache=$Cache;lane=$Lane;size=$Size;pairs=$Pairs;seed=$SeedSha;save=$SaveSha
            reporter=$ReporterSha;repeat=[bool]$Repeat;shot=[bool]$Shot}
        $plan=New-Matrix $c
        New-Item -ItemType Directory -Path $Job | Out-Null
        $plan | ConvertTo-Json -Depth 10 | Set-Content -LiteralPath "$Job\plan.json" -Encoding UTF8
        $plan.rows.line | Set-Content -LiteralPath "$Job\$name.txt" -Encoding ascii
        Write-Host "diagnostic only / validated=false / tested 0 of $($plan.rows.Count/2)"
        Write-Host "-JobFile $Job\$name.txt -RunnerArgs `"-Gate $Here\gate.ps1 -Reporter $reporter`""
        exit 0
    }
    if ($Action -ne 'Collect') { throw 'expected Check, Scout, Getters, Plan or Collect' }
    if (!$Lab) { throw 'supply -Lab for batch logs' }
    $saved=Get-Content -Raw -LiteralPath "$Job\plan.json" | ConvertFrom-Json
    $plan=New-Matrix $saved.config
    if ($saved.config.name -cne $name -or ($plan | ConvertTo-Json -Depth 10) -cne ($saved | ConvertTo-Json -Depth 10) -or
        ($plan.rows.line -join '|') -cne ((Get-Content -LiteralPath "$Job\$name.txt") -join '|')) { throw 'plan drift' }
    exit (Collect-Matrix $plan)
} catch {
    $reason="suite $Action refused - " + ($_.Exception.Message -replace '\s+',' ')
    # An inner script's exit 1 only sets LASTEXITCODE in a -File wrapper.
    if ($MyInvocation.ScriptName) { throw $reason }
    [Console]::Error.WriteLine($reason)
    exit 1
}
