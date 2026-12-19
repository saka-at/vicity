# Windows PowerShell 5.1. Synthetic files only, no launcher or executable.
param([string]$Luau,[switch]$CompareR4,[switch]$CompareR7,[switch]$CompareR8,[switch]$CompareR9)
. "$PSScriptRoot\suite.ps1"
$passed=0
function Check($ok,$what) {
    if (!$ok) { throw "suite test failed $what" }
    $script:passed++
}
function Reject([scriptblock]$action,$pattern) {
    try { & $action | Out-Null } catch {
        if ("$_" -notmatch $pattern) { throw }
        $script:passed++
        return
    }
    throw "expected $pattern"
}
function Add-Line($message) { $notes.Add($message) }
# Extract the gate's actual polling loop, excluding all launch, ownership and
# shutdown statements. Substitute only the native memory/CPU counter provider.
class SuiteTestCounters {
    static [object] $Memory
    static [object] Read() { return [SuiteTestCounters]::Memory }
    static [double] Cpu([object]$handle) { return $handle.Elapsed.TotalSeconds }
}
$loops=@(foreach ($statement in $ast.EndBlock.Statements) {
    if ($statement -is [Management.Automation.Language.TryStatementAst]) {
        $statement.Body.Statements | Where-Object { $_ -is [Management.Automation.Language.WhileStatementAst] }
    }
})
if ($loops.Count -ne 1) { throw 'expected one top-level gate polling loop' }
$poll=[scriptblock]::Create($loops[0].Extent.Text.Replace('[VicityGate.Mem]','[SuiteTestCounters]'))

$model='0x6B13B6B43F959856'
$sample="sample x=0.000 y=0.000 z=0.000 yaw=0.00 speed=1.00 hour=12 minute=0 actor=vehicle driver=1 model=$model"
$view='view yaw=0.00 pitch=0.00 fov=60.00 active=1 prev=3476688673 next=3476688673 weather=CLEAR frozen=1 rain=0.000 wet=0.000 paused=1 age_ms=20000 s=1'
$camera='camera attempt=params x=0.000 y=0.000 z=1.500 roll=0.00 enabled=1 game=0 idle=0 gyaw=45.00 gpitch=-8.00 gfov=49.55'
$readyView='view_ready created_cam=0 verified=1 applied=1 yaw=0.00 rel=0.00 pitch=0.00 fov=60.00 frozen=1'
$surface="surface id=$('b'*32) interior=0 water=0 oncar=0 boat=0 car=1 seat=-1 ground=0.000 snap=1 loaded=1 rt=0.550 cam=1 scene=0 done"
$placed='probe placed x=0.000 y=0.000 z=1.824 req_x=0.000 req_y=0.000 req_z=0.000 xy=0.000 dz=1.824 hour=12 minute=0 done'
$getter='probe CLOCK::GET_CLOCK_HOURS sig=->i32 candidate_units=hour raw=number:12 ok=1'
function Invoke-TestLoop($case) {
    $Bin=$runDir=Join-Path $tmp $case
    New-Item -ItemType Directory $Bin | Out-Null
    $worldScript="$Bin\watched.luau"; $liveFile="$Bin\input-live.txt"; $vise="$Bin\vise.log"
    if ($case -ne 'missing') { [IO.File]::WriteAllText("$Bin\vise_core.dll",'stub') }
    [IO.File]::WriteAllText($vise,"old log`n")
    [IO.File]::WriteAllText($liveFile,'')
    [SuiteTestCounters]::Memory=$null; $MemoryStopMB=100
    $id=if ($case -in 'append','retry','missed') { 'city' } else { 'low-flyover' }
    if ($case -in 'probe','survey') { $id=$case }
    $path="$tmp\$id.scenario"
    if ($case -eq 'full7') {
        $root="$Here\scenarios\suite-v2"
        $path="$root\full7.scenario"
        $manifest=Get-Content "$root\routes.json" -Raw | ConvertFrom-Json
    } else {
        $root=$tmp
        $manifest=Get-SuiteManifest $tmp
    }
    $sc=Read-Scenario $path
    $suite=Get-SuiteRoute $manifest $root $path $sc $policy
    if ($case -eq 'missed') { $sc.Segments[0].Steps[1].T=29.9 }
    $suite.Boot=if ($case -eq 'cap') { 2 } else { 4 }
    $clock=@{Elapsed=@{TotalSeconds=0.0}}
    $proc=@{HasExited=$false;Handle=$clock}
    $frames=$Bin; $Foreground=$true; $NoPictures=$case -notin 'probe','full7'; $MaxBackgroundCpuPercent=12
    $PlayDraws=1000; $PlayLines=2; $WorldTimeout=45; $BootTimeout=600
    $phase='boot'; $why=''; $ended=$firstFrame=$false; $segIndex=-1
    $seg=$pictureAt=$stallAt=$null; $routeId=''; $routeRan=$false; $held=@{}
    $run=$nextPress=$bootFrom=$nextMem=0
    $notes=New-Object Collections.Generic.List[string]
    $rejections=New-Object Collections.Generic.List[string]
    $ran=New-Object Collections.Generic.List[object]
    $cpuSamples=New-Object Collections.Generic.List[object]
    $fake=@{seq=0;retries=0;polls=0}
    function Measure-GateOutsideCpu($previous,$current) {
        if (!$fake.cpu) { $fake.cpu=$previous }
        return 0
    }
    function Add-Line($message) {
        $notes.Add($message)
        if ($case -eq 'partial' -and $message -like 'pad request * stick r 0 0') {
            [IO.File]::AppendAllText($liveFile,'broken')
        }
    }
    function Write-Reply($event) {
        if ($event -like 'sample x=0.000 y=0.000 *') { Write-Reply $view; Write-Reply $surface }
        $fake.seq++
        $tick=[int]($clock.Elapsed.TotalSeconds*1000)
        $line="S93 run=$($suite.Nonce) seq=$($fake.seq) tick_ms=$tick event=$event`n"
        [IO.File]::AppendAllText($vise,$line)
    }
    function Start-Sleep($Milliseconds) {
        if ($Milliseconds -eq 10) {
            $fake.retries++
            if ($case -eq 'retry') { $fake.padLock.Dispose() }
            return
        }
        if (++$fake.polls -gt 200*$sc.Segments.Count) { throw "poll limit $case $phase" }
        $t=$clock.Elapsed.TotalSeconds
        $clock.Elapsed.TotalSeconds=switch ($phase) {
            boot { if (!$t) { 1 } else { $t+3 } }
            warmup { $phaseEnd }
            next { $t+0.1 }
            prepare { if ($case -eq 'late') { $phaseEnd } else { $t+1 } }
            guard { $t+0.5 }
            segment { $t+0.5 }
            drain { if ($case -eq 'timeout') { $phaseEnd+0.1 } else { $t+1 } }
            default { throw "unexpected phase $phase" }
        }
    }
    function Read-NewLines {
        if (!$NoPictures -and (Test-Path -LiteralPath "$frames\now")) {
            # File consumption is observed on the following half-second poll.
            $fake.pictureTimes+=@($now-$segStart)
            Remove-Item -LiteralPath "$frames\now"
        }
        if ($case -eq "device-$phase") { return 'host GPU device removed' }
        if ($phase -eq 'segment') {
            if ($case -eq 'quitTimed') { $proc.HasExited=$true; return }
            if ($case -eq 'memory') { [SuiteTestCounters]::Memory=@(5,0) }
        }
        if ($phase -eq 'boot') {
            # The second qualifying draw line coincides with a due press.
            $draws=if ($now -ge 7) { 1200 } else { 500 }
            return "t vicity_gpu::host: 60 fps, $draws draws/frame"
        }
        if ($phase -eq 'prepare') {
            if (!$fake.scriptLock) { $fake.scriptLock=[IO.File]::OpenRead($worldScript) }
            switch ($case) {
                'exit' { $proc.HasExited=$true; return }
                disappear { Remove-Item -LiteralPath $vise; return }
                rotate { [IO.File]::WriteAllText($vise,''); return }
                truncated { Write-Reply 'sample x=0.000 y=0.'; return }
                failure { Write-Reply 'failure actor lost'; return }
                nonce {
                    [IO.File]::AppendAllText($vise,"S93 run=old seq=1 tick_ms=1 event=motion_ready`n")
                    return
                }
            }
            if (!$suite.Stage) {
                if ($case -eq 'probe') { Write-Reply $getter; Write-Reply $placed }
                if ($case -eq 'survey' -and !$segIndex) {
                    Write-Reply 'skip unstreamed'
                    Write-Reply 'release'
                    $fake.seq=0
                    $fake.scriptLock.Dispose()
                    $fake.scriptLock=$null
                    return
                }
                Write-Reply 'setup'
                if ($suite.Setup.Count) { return }
            }
            if ($case -eq 'noEvidence') { Write-Reply 'world_done'; return }
            if ($case -eq 'collision') { Write-Reply 'world_done max_load_ms=20000'; return }
            Write-Reply 'world_done max_load_ms=19999'
            Write-Reply ($readyView.Replace('created_cam=0',"created_cam=$([int]($suite.Kind -in 'flyover','on-foot'))"))
            Write-Reply 'motion_ready'
            if ($case -eq 'duplicate') { $fake.seq--; Write-Reply 'motion_ready' }
            Write-Reply $sample
            if ($case -eq 'stall') { return 'vicity_gpu::stall: no frame begun for 30 s (stub)' }
        } elseif ($phase -eq 'guard' -or $phase -eq 'segment') {
            if ($case -eq 'probe' -and $phase -eq 'segment' -and !$fake.metro) {
                $fake.metro=$true
                Write-Reply ($placed.Replace('dz=1.824 hour=12','dz=-1.671 hour=23'))
            }
            if ($case -eq 'stale') { return }
            if ($case -eq 'early') { Write-Reply 'release'; return }
            if ($phase -eq 'guard' -and $now -ge $suite.Ready+3) {
                # Log polling itself took 125 ms. Never timestamp at the deadline.
                $clock.Elapsed.TotalSeconds+=0.125
                if ($case -eq 'lateStart') { $clock.Elapsed.TotalSeconds+=0.375 }
                if ($case -in 'append','retry') { $fake.padLock=[IO.File]::OpenRead($liveFile) }
            }
            Write-Reply $sample
        } elseif ($phase -eq 'drain' -and $case -ne 'timeout') {
            if ($suite.Priming) {
                Write-Reply ($view.Replace('weather=CLEAR','weather=RAIN'))
                Write-Reply 'probe attempt=params released=1 exists=0'
                Write-Reply 'probe cleanup paused=0 frozen=0'
                Write-Reply 'probe restored game=1 idle=0 yaw=0.00 pitch=0.00 fov=60.00'
            }
            Write-Reply 'release'
            if ($case -eq 'full7') {
                $fake.seq=0
                $fake.scriptLock.Dispose()
                $fake.scriptLock=$null
            }
        }
    }
    try { . $poll } finally {
        if ($fake.padLock) { $fake.padLock.Dispose() }
        if ($fake.scriptLock) { $fake.scriptLock.Dispose() }
    }
    if ($case -eq 'vanished') { Remove-Item -LiteralPath $vise }
    Save-SuiteTrace $suite $runDir $why $rejections
    @{phase=$phase;why=$why;ended=$ended;notes=$notes;ran=$ran;cpu=$cpuSamples;fake=$fake
      suite=$suite;rejections=$rejections;step=$stepIndex}
}

# Optional stock Luau CLI with a synthetic, by-value VISE host.
function Test-LuauRoute($route,$segment,$fault='',$mode='throw',$variant='') {
    $stub=@'
local tickFn,step
local count,peak,dropped,aligns = 0,0,0,0
local function hostLog(line)
    count+=1
    peak=math.max(count,peak)
    if count>16 then dropped+=1 return end
    assert(#line<=256,"VISE payload")
    print(line)
end
local player,empty,car = string.rep("\1",16),string.rep("\0",16),string.rep("\2",16)
local occupied = false
local x,y,z,yaw,h,m,w,active,pitch,rotation = 0,0,0,0,12,0,1,false,0,0
local cx,cy,cz,enabled,exists,paused,frozen = 0,0,0,false,false,false,false
local stage = "game"
local function invoke(name,sig,a,b,c,d,e,f,g,hf,i,j)
    local n=name:match("::(.+)")
    if "@FULL7@"=="True" then
        if n=="GET_RAIN_LEVEL" then
            if "@FAIL@"=="gap" then
                if step<3 or (step>=432 and step<865 and (step<520 or step>=535)) then return 0 end
            elseif "@FAIL@"=="dry" or ("@FAIL@"=="lateRain" and step<265) then return 0 end
        end
        if n=="PLACE_ENTITY_ON_GROUND_PROPERLY" then x,y,z=@SNAP@ return true end
        if n=="GET_PREV_WEATHER_TYPE_HASH_NAME" or n=="GET_NEXT_WEATHER_TYPE_HASH_NAME" then return if w==10 then 794157758 else 3476688673 end
        if n=="GET_INTERIOR_FROM_ENTITY" then return @INTERIOR@ end
        if n=="IS_ENTITY_IN_WATER" then return @WATER@==1 end
        if n=="IS_PED_ON_VEHICLE" then return @ONCAR@==1 end
    end
    if "@FAIL@"=="noGround" and (n=="PLACE_ENTITY_ON_GROUND_PROPERLY" or n=="GET_ENTITY_HEIGHT_ABOVE_GROUND") then return nil end
    if n=="IS_THIS_MODEL_A_BOAT" then return "@KIND@"=="boat" end
    if n=="IS_THIS_MODEL_A_CAR" then return "@KIND@"=="drive" end
    if n=="SET_CAM_FOV" then print("FOV setter") end
    if n=="@FAULT@" and ("@VARIANT@"=="" or stage=="@VARIANT@") and
        (n~="RENDER_SCRIPT_CAMS" or a==("@FAIL@"~="release")) and (n~="SET_CAM_ACTIVE" or b) then
        if "@FAIL@"=="omit" then return nil end
        if "@FAIL@"=="zero" then return 0 end
        if "@FAIL@"=="high" then return 4 end
        if "@FAIL@"=="positive" then return true end
        if "@FAIL@"=="timeout" then return false end
        if "@FAIL@"=="false" then return false end
        error("native rejected")
    end
    if "@FAIL@"=="legacy" then print("native "..name) end
    if n=="GET_PLAYER_PED" then return player
    elseif n=="GET_VEHICLE_PED_IS_USING" then return if occupied then car else empty
    elseif n=="GET_SEAT_PED_IS_USING" then return -1
    elseif n=="GET_CLOSEST_VEHICLE" then return car
    elseif n=="GET_PED_IN_VEHICLE_SEAT" then return if occupied then player else empty
    elseif n=="TASK_WARP_PED_INTO_VEHICLE" then occupied=true
    elseif n=="TASK_VEHICLE_DRIVE_STRAIGHT_TO_POINT" then print("task sent")
    elseif n=="GET_ENTITY_SPEED" or n=="GET_INTERIOR_FROM_ENTITY" or n=="GET_CONTROL_NORMAL" then return 0
    elseif n=="GET_ENTITY_MODEL" then return "0x6b13b6b43f959856"
    elseif n=="GET_ENTITY_COORDS" then return x,y,z
    elseif n=="GET_ENTITY_SPEED_VECTOR" then return 0,0,0
    elseif n=="SET_ENTITY_COORDS_NO_OFFSET" then x,y,z=b,c,d
    elseif n=="SET_ENTITY_HEADING" then yaw=b
    elseif n=="GET_ENTITY_HEADING" then return if yaw == 0 then math.rad(359.996) else yaw
    elseif n=="GET_ENTITY_HEIGHT_ABOVE_GROUND" then return 0.4
    elseif n=="SET_CLOCK_TIME" then h,m=a,b
    elseif n=="GET_CLOCK_HOURS" then return h
    elseif n=="GET_CLOCK_MINUTES" then return m
    elseif n=="PAUSE_CLOCK" then paused=a
    elseif n=="_IS_CLOCK_PAUSED" then return paused
    elseif n=="_SET_WEATHER_TYPE_FROZEN" then frozen=a
    elseif n=="_GET_WEATHER_TYPE_FROZEN" then return frozen
    elseif n=="CREATE_CAMERA_WITH_PARAMS" or n=="CREATE_CAMERA" then
        assert(not exists and not active and not enabled)
        if n=="CREATE_CAMERA_WITH_PARAMS" then
            assert(sig=="u32,v3,v3,f32,b,i32->i32" and a==0x019286A9 and hf==60 and i and j==2)
            cx,cy,cz,pitch,rotation=b,c,d,e,g
        else
            assert(a==(if stage=="scripted" then 0x019286A9 else 0x397ED48C) and b)
        end
        exists=true
        return 1
    elseif n=="DOES_CAM_EXIST" then return exists
    elseif n=="SET_CAM_ACTIVE" then enabled=b
    elseif n=="RENDER_SCRIPT_CAMS" then
        if a then
            assert(enabled==(stage~="r8") and b==(stage=="eased") and c==(if b then 250 else 0) and d and not e and f==0)
        end
        active=a and enabled
    elseif n=="IS_CAM_ACTIVE" then return enabled
    elseif n=="IS_CINEMATIC_IDLE_CAM_RENDERING" then return false
    elseif n=="IS_GAMEPLAY_CAM_RENDERING" then return not active
    elseif n=="GET_GAMEPLAY_CAM_ROT" then return 0,0,0
    elseif n=="GET_GAMEPLAY_CAM_FOV" then return 49.55
    elseif n=="GET_CAM_COORD" then return cx,cy,cz
    elseif n=="GET_CAM_ROT" then return pitch,0,rotation
    elseif n=="GET_CAM_FOV" then return 60
    elseif n=="IS_CAM_RENDERING" then return active
    elseif n=="SET_CAM_ROT" then
        pitch,rotation=b,d
        aligns+=1
        if "@FAIL@"=="void" then return nil end
    elseif n=="SET_CAM_COORD" then
        cx,cy,cz=b,c,d
        if "@KIND@"=="on-foot" and "@FAIL@"=="void" then
            assert(b==x and c==y and d==z+1.5)
            return nil
        end
    elseif n=="DESTROY_CAM" then assert(not enabled) exists=false print("destroyed",active)
    elseif n=="GET_FINAL_RENDERED_CAM_COORD" then return cx,cy,cz
    elseif n=="GET_FINAL_RENDERED_CAM_ROT" then return pitch,0,rotation
    elseif n=="GET_FINAL_RENDERED_CAM_FOV" then return 60
    elseif n=="SET_WEATHER_TYPE" then w=a+1
    elseif n=="GET_PREV_WEATHER_TYPE_HASH_NAME" or n=="GET_NEXT_WEATHER_TYPE_HASH_NAME" then return w
    elseif n=="IS_ENTITY_IN_WATER" or n=="IS_PED_ON_VEHICLE" then return false
    elseif n=="GET_RAIN_LEVEL" or n=="_GET_RAIN_PUDDLE_LEVEL" then return if w==10 then 0.5 else 0 end
    return true
end
local function resolve(name)
    if "@FAIL@"=="unresolved" and name=="CAMERA::@FAULT@" then return nil end
    return "0x000000000000AbCd"
end
local vise={native={call=invoke,resolve=resolve,handle_valid=function(a) return a ~= empty end},
    on_tick=function(fn) tickFn=fn end, log=hostLog, joaat=function(s) return if s=="RAIN" then 9 else 4000000000 end}
'@
    $stub=$stub.Replace('@KIND@',$route.Kind).Replace('@FAULT@',$fault).Replace('@FAIL@',$mode).Replace('@VARIANT@',$variant)
    $stub=$stub.Replace('@FULL7@',([bool]$route.Full7).ToString())
    if ($route.Full7) {
        $scene=$route.Full7.scenes | Where-Object id -CEQ $segment.Name
        $p=$scene.camera
        $snap=(@($p[0],$p[1],($p[2]-1.5)) | ForEach-Object { ([double]$_).ToString($Inv) }) -join ','
        $stub=$stub.Replace('@SNAP@',$snap).Replace('@INTERIOR@',[string]$scene.interior).Replace('@WATER@',[string]$scene.water).Replace('@ONCAR@',[string]$scene.oncar)
    } else {
        $stub=$stub.Replace('@SNAP@','0,0,0').Replace('@INTERIOR@','0').Replace('@WATER@','0').Replace('@ONCAR@','0')
    }
    $loop='for i=1,1250 do step=i count=0 tickFn(0.1) end'
    $code=$stub+[Environment]::NewLine+(Get-SuiteLua $route $segment)+[Environment]::NewLine+$loop+
        ' print("budget",peak,dropped,aligns)'

    $code=$code.Replace('attempt, applied, cameraMatches = label','stage = label; attempt, applied, cameraMatches = label')
    if ($mode -eq 'abort') {
        $code=$code.Replace('local function tick()', "local function tick() if cam and ('$variant'=='' or stage=='$variant') then error('injected abort') end")
    }
    [IO.File]::WriteAllText("$tmp\stub.luau",$code)
    $output=@(& $Luau "$tmp\stub.luau")
    Check ($LASTEXITCODE -eq 0 -and $output[-1] -match '^budget\s+([1-8])\s+0\s+(\d+)$') "host cap $mode $fault $($output[-1])"
    $budget=$Matches
    if (!$route.ProvenOnly -and $route.Scout -and $fault -notin '_GET_WEATHER_TYPE_FROZEN','CLEAR_WEATHER_TYPE_PERSIST') {
        Check (($output -match 'cleanup paused=0 frozen=0') -and ($output -match 'CLEAR_WEATHER_TYPE_PERSIST attempt=') -and
            ($output -match 'CLEAR_OVERRIDE_WEATHER attempt=')) "environment cleanup $variant $mode $fault"
    }
    if ($variant) {
        Check ($output -match "attempt=$variant begin") "reached $variant"
        if ($mode -ne 'unresolved') {
            Check ($output -match "attempt=$variant released=1 exists=0") "destroy $variant $mode"
            Check ($output -match "RENDER_SCRIPT_CAMS attempt=$variant action=false") "switch off $variant $mode"
            Check ($output -match "SET_CAM_ACTIVE attempt=$variant action=false") "deactivate $variant $mode"
        }
        if ($mode -eq 'false') {
            Check (($output -match "::$fault=unavailable ok=0 return=false") -and ($output -match 'event=release')) "guard $variant"
            return
        }
        if ($mode -eq 'unresolved') {
            Check (($output -match "::$fault=unavailable ok=0 return=unresolved") -and !($output -match 'destroyed')) "preflight $variant"
            return
        }
    }
    if ($mode -eq 'high') { Check ($budget[1] -eq '8') 'worst case drains eight' }
    if ($mode -eq 'abort') {
        Check (($output -match 'event=failure .*injected abort') -and ($output -match '^destroyed\s+false$') -and
            ($output -match 'event=release')) 'render off and destroy on script error'
        return
    }
    if (!$route.ProvenOnly -and $route.Kind -in 'on-foot','flyover' -and !$fault) {
        Check ([int]$budget[2] -gt 360 -and @($output -eq 'FOV setter').Count -gt 360) 'hold view throughout visit'
        Check (($output -match '^destroyed\s+false$') -and ($output -match 'cam=1 done') -and ($output -match 'age_ms=\d+ s=1')) 'release after held samples'
        if ($mode -eq 'void') {
            Check (($output -match 'applied=1') -and !($output -match 'SET_CAM_.*=unavailable')) 'explicit nil setter with rendered effect'
        }
    } elseif ($route.ProvenOnly -or $route.Kind -in 'drive','boat') {
        Check (!($output -eq 'FOV setter')) 'no unsolicited FOV setter'
    }
    $output=$output[0..($output.Count-2)]
    if ($mode -eq 'release' -or $fault -in 'DESTROY_CAM','_GET_WEATHER_TYPE_FROZEN','CLEAR_WEATHER_TYPE_PERSIST') {
        $step=if ($fault -eq '_GET_WEATHER_TYPE_FROZEN') { 'weather' } else { $fault }
        Check ($output[-1] -like "*event=failure release failed $step*") "release failure names step $step"
        return
    }
    Check ($LASTEXITCODE -eq 0 -and $output[-1] -like '*event=release*' -and !($output -match 'event=failure')) "Luau execution $($output -match 'event=failure')"
    $route.Ended=100
    if ($route.Full7) {
        Check (@($output -match 'event=probe attempt=.* begin$').Count -eq 1 -and ($output -match 'attempt=params begin')) 'only params'
        Check (!($output -match 'GET_GAMEPLAY_CAM_(ROT|FOV)')) 'drop gameplay angles during Full7'
        $ready=[int](($output -match 'event=motion_ready')[0] -replace '^.*tick_ms=(\d+).*','$1')
        function Get-Stamp {
            $tick=[int]($line -replace '^.*tick_ms=(\d+).*','$1')
            $stamp.AddMilliseconds($tick-$ready-3000).UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ',$Inv)
        }
        $startChecked=$false
        foreach ($line in ($output -match '^S93 ')) {
            Receive-SuiteEvent $route $line 1
            if ($segment.Weather -eq 'RAIN' -and !$route.Priming -and !$startChecked -and
                $route.Tick -ge $ready+3000) {
                Start-Full7RainWindow $route $segment.Name
                $startChecked=$true
            }
        }
        return
    }
    foreach ($line in $output) { Receive-SuiteEvent $route $line 1 }
    $framesOut=@(Read-SuiteFrames $route.Trace $route.Nonce -Scout:([bool]$route.Scout) -ProvenOnly:([bool]$route.ProvenOnly))
    if ($route.ProvenOnly) {
        foreach ($revision in @(
            if ($CompareR4) { '9bdd63c' }
            if ($CompareR7) { 'b10f6b8' }
            if ($CompareR8) { 'f01e2ba' }
            if ($CompareR9) { 'f29f9b6' }
        )) {
            # Same synthetic host, nonce, arguments and clock. Compare the
            # native stream and log bytes separately. FIFO defers writes.
            $old=git show ${revision}:tools/gate/suite-world.luau
            if ($LASTEXITCODE) { throw "$revision source unavailable" }
            $oldDir="$tmp\r4"
            [void][IO.Directory]::CreateDirectory($oldDir)
            [IO.File]::WriteAllLines("$oldDir\suite-world.luau",$old)
            $oldLua=& { $Here=$oldDir; Get-SuiteLua $route $segment }
            [IO.File]::WriteAllText("$tmp\r4.luau",$stub+[Environment]::NewLine+$oldLua+[Environment]::NewLine+$loop)
            $prior=@(& $Luau "$tmp\r4.luau")
            Check ($LASTEXITCODE -eq 0 -and (($prior -match '^native ') -join '|') -ceq (($output -match '^native ') -join '|')) "$revision native order"
            Check ((($prior -notmatch '^native ') -join '|') -ceq (($output -notmatch '^native ') -join '|')) "$revision log bytes"
        }
        Check (!($output -match 'native (CAMERA|TASK|VEHICLE|INTERIOR)::|native .*IN_WATER|native .*ON_VEHICLE|native .*HEIGHT_ABOVE|native MISC::.*GET|event=(view |surface )')) 'r4 native path'
        Check (($output -match ' d=0.400 hour=12 minute=0$') -and ($output -match 'created_cam=unknown camera=unknown$')) 'r4 placement and readiness'
        return
    }
    if ($fault) {
        Check (($output -match 'event=probe placed ') -and !($output -match 'event=skip')) "place even with $fault"
        if ($mode -eq 'timeout') {
            Check ($route.Unstreamed -and $route.Stage -eq 5 -and ($output -match 'stream=unavailable ok=0')) 'still visit unstreamed point'
        } elseif ($mode -eq 'high') {
            Check (($output -match 'ground=-9.600 attempt=3 done') -and ($output -match ' z=-5.600 req_x=.*req_z=0.000 .*dz=-5.600')) 'two bounded retries at measured ground plus one'
        } elseif ($mode -eq 'noGround') {
            Check (($output -match 'ground=unavailable attempt=1 done') -and !($output -match 'attempt=2') -and
                ($output -match ' z=1.400 req_x=.*req_z=1.000 .*dz=0.400')) 'no snap or height keeps given seed'
        } elseif ($mode -eq 'positive') {
            Check (($output -match 'water=1') -and !($output -match 'verified=1')) 'wet point still visited'
        } else {
            Check (@($output -match "::${fault}=unavailable ok=0(?: return=(nil|false|throw|number|void))?$").Count -eq 1) "named unavailable $mode $fault"
            if ($fault -in 'CREATE_CAMERA_WITH_PARAMS','SET_CAM_ACTIVE','SET_CAM_ROT','SET_CAM_FOV','RENDER_SCRIPT_CAMS','GET_FINAL_RENDERED_CAM_COORD') {
                Check ($output -match 'applied=0') "no camera credit $fault"
            }
            if ($fault -notin 'PLACE_ENTITY_ON_GROUND_PROPERLY','DESTROY_CAM','GET_ENTITY_HEIGHT_ABOVE_GROUND','TASK_VEHICLE_DRIVE_STRAIGHT_TO_POINT') {
                Check (($output -match 'verified=0') -and !($output -match 'verified=1')) "unverified $fault"
            }
        }
        return
    }
    Check ($framesOut.Count -gt 400 -and $framesOut[0].fields.yaw -eq '0.00' -and $framesOut[0].fields.model -ceq $model) 'Luau observation roundtrip'
    if ($route.CameraProbe -and $segment.Name -eq 'wet-long') {
        $settled=@($framesOut | Where-Object { $_.view.tracking -eq '1' })
        $cameraStart=@($settled | Where-Object { $_.camera.attempt -eq 'params' })[0]
        Check (($cameraStart.tick-$settled[0].tick) -in (9900..10200)) 'wet-long delayed camera'
        Check ($cameraStart.view.age -gt 10000 -and $cameraStart.camera.x -eq '-1108.000') 'synchronized weather age and camera'
    } elseif ($route.CameraProbe) {
        $order=@($output -match 'event=probe attempt=\w+ begin' | ForEach-Object { ($_ -split '=')[-1].Split(' ')[0] })
        Check (($order -join ',') -ceq 'r8,activated,scripted,eased,params') 'fixed camera trial order'
        Check (!($output -match '=unavailable') -and ($output -match 'applied=1') -and @($output -match '^destroyed\s+false$').Count -eq 5) 'all attempts released'
        Check ($output -match 'event=probe restored game=1 idle=0') 'return to gameplay before reload'
        $ticks=@($output -match 'event=probe (attempt=r8 begin|CAMERA::SET_CAM_COORD attempt=r8 |CAMERA::RENDER_SCRIPT_CAMS attempt=r8 action=true)' |
            ForEach-Object { [int]($_ -replace '^.*tick_ms=(\d+) .*','$1') })
        Check ($ticks.Count -eq 3 -and $ticks[1]-$ticks[0] -ge 2000 -and $ticks[2]-$ticks[1] -ge 2000) 'separate r8 creation, aim, render'
        foreach ($label in $order) {
            Check (@($framesOut | Where-Object { $_.camera.attempt -eq $label }).Count -ge 25) "samples $label"
        }
    }
    if ($route.Probe) {
        Check (@($output -match ' xy=0.000 dz=0.400 ').Count -eq 2 -and ($output -match 'prev=10 next=10 weather=RAIN')) 'Luau horizontal and vertical, weather change'
    }
    if ($route.Entry.task) { Check (@($output -eq 'task sent').Count -eq 1) 'one task' }
}
$notes=New-Object Collections.Generic.List[string]
$tmp=Join-Path ([IO.Path]::GetTempPath()) ([guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $tmp | Out-Null
try {
    $LaneFile="$tmp\lane.json"
    Reject { Read-SuiteLane $LaneFile } 'missing suite lane file'
    [IO.File]::WriteAllText($LaneFile,'{broken')
    Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file'
    $example=[IO.File]::ReadAllText("$Here\suite-lane.example.json").Replace('<LAB>',$tmp.Replace('\','\\'))
    [IO.File]::WriteAllText($LaneFile,$example.Replace('beside-exe','other'))
    Reject { Read-SuiteLane $LaneFile } 'replacement rule'
    [IO.File]::WriteAllText($LaneFile,($example -replace '[a-f0-9]{64}',''))
    Reject { Read-SuiteLane $LaneFile } 'invalid suite replacement SHA-256'
    [IO.File]::WriteAllText($LaneFile,$example.Replace('VICITY_ALIAS_SHARE','VICITY_SHADER_REPLACE'))
    Reject { Read-SuiteLane $LaneFile } 'invalid suite lane switch VICITY_SHADER_REPLACE'
    [IO.File]::WriteAllText($LaneFile,$example,[Text.Encoding]::Unicode)
    Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file'
    [IO.File]::WriteAllText($LaneFile,$example)
    $locked=[IO.File]::Open($LaneFile,'Open','Read','None')
    try { Reject { Read-SuiteLane $LaneFile } 'unreadable suite lane file' } finally { $locked.Dispose() }
    $policy=Read-SuiteLane $LaneFile
    Check ($policy.Sha -ceq (Get-Sha256 $LaneFile)) 'lane hashes original bytes'
    foreach ($side in 'A','B') {
        $folder="$tmp\$side\shader-replace"
        New-Item -ItemType Directory -Path "$folder\vignette" | Out-Null
        [IO.File]::WriteAllText("$folder\vignette\a",'')
        [IO.File]::WriteAllText("$folder\Z",'abc')
        Check ((Get-SuiteReplacementHash $folder) -ceq $policy.Replacement) 'example ordinal relative names and file bytes'
        [IO.File]::WriteAllText("$tmp\$side\vicity-engine.exe","$side Present did not plainly succeed")
    }
    New-Item -ItemType Directory -Path "$tmp\empty" | Out-Null
    Reject { Get-SuiteReplacementHash "$tmp\empty" } 'empty replacement folder'
    $junction="$tmp\link"
    New-Item -ItemType Junction -Path $junction -Target "$tmp\empty" | Out-Null
    try { Reject { Get-SuiteReplacementHash $junction } 'replacement link refused' }
    finally { [IO.Directory]::Delete($junction) }
    $src=$root93
    $m=Get-SuiteManifest $src
    $path="$src\sunset.scenario"
    $sc=Read-Scenario $path
    Reject { Get-SuiteRoute $m $src $path $sc $policy } 'unresolved'
    $sc.Name='s93-scout-probe'; $sc.Segments[0].Time=@(12,0)
    $r=Get-SuiteRoute $m $src $path $sc $policy
    Check $r.Scout 'local probe'
    $probe=([IO.File]::ReadAllText($path) -replace 'name s93-v1-sunset','name s93-scout-probe' -replace 'segment sunset 30','segment probe 30' -replace 'time \d+ \d+','time 12 0')
    [IO.File]::WriteAllText("$tmp\probe.scenario",$probe)
    if ($Luau) {
        Test-LuauRoute (Get-SuiteRoute $m $src $path $sc $policy) $sc.Segments[0]
        Test-LuauRoute (Get-SuiteRoute $m $src $path $sc $policy -ProvenOnly) $sc.Segments[0] '' legacy
    }
    $sc.Save='other'
    Reject { Get-SuiteRoute $m $src $path $sc $policy } 'preset differs'
    $m.boot_presses=4; $m.getters_confirmed=$true
    [IO.File]::WriteAllLines("$tmp\points.csv",@('x,y,z,heading,time,weather,label','0,0,1,90,12:00,CLEAR,test1','1,2,3,240,23:00,RAIN,test2'))
    foreach ($bad in 'relative',"$tmp\..\points.csv","$tmp\.\points.csv","$tmp\p[0].csv","$tmp-other\points.csv") {
        Reject { New-SuiteSurvey $bad "$tmp\out" $tmp } 'simple|outside'
        Reject { New-SuiteSurvey "$tmp\points.csv" $bad $tmp } 'simple|outside'
    }
    New-Item -ItemType Junction -Path $junction -Target "$tmp\empty" | Out-Null
    try { Reject { New-SuiteSurvey "$tmp\points.csv" "$junction\out" $tmp } 'link refused' }
    finally { [IO.Directory]::Delete($junction) }
    New-SuiteSurvey "$tmp\points.csv" "$tmp\generated" $tmp
    Reject { New-SuiteSurvey "$tmp\points.csv" "$tmp\generated" $tmp } 'already exists'
    New-SuiteSurvey "$tmp\points.csv" "$tmp\legacy" $tmp -ProvenOnly
    $legacy=Read-Scenario "$tmp\legacy\survey.scenario"
    $legacyRoute=Get-SuiteRoute $m $src $path $legacy $policy
    Check ($legacyRoute.ProvenOnly -and $legacyRoute.Survey) 'ProvenOnly batch scenario'
    if ($Luau) { Test-LuauRoute $legacyRoute $legacy.Segments[0] '' legacy }
    [IO.File]::WriteAllLines("$tmp\auto.csv",@('x,y,z,heading,time,weather,label','0,0,,90,12:00,CLEAR,a','0,0,?,90,12:00,CLEAR,b'))
    New-SuiteSurvey "$tmp\auto.csv" "$tmp\height" $tmp
    $height=Read-Scenario "$tmp\height\survey.scenario"
    Check ($height.Segments[0].Teleport[2] -eq 0 -and $height.Segments[1].Teleport[2] -eq 0) 'unknown z seeds'
    Check (!(Test-SuiteControls $m)) 'no tracked controls'
    foreach ($key in 'interior','oncar','water') {
        $pair=$m.'getters-confirmed'.$key
        $pair.negative=@{run='a'*32;value=0}
        $pair.positive=@{run='b'*32;value=1}
    }
    Check (Test-SuiteControls $m) 'both controls'
    $m.'getters-confirmed'.water.positive=@{run='bad';value=[long]1}
    Check (!(Test-SuiteControls $m)) 'long does not bypass nonce check'
    $m.'getters-confirmed'.water.positive=@{run='b'*32;value=1}
    foreach ($key in 'interior','oncar','water') {
        $pair=$m.'getters-confirmed'.$key
        foreach ($bad in $null,0,'1',$true) {
            $pair.positive.value=$bad
            Check (!(Test-SuiteControls $m)) "missing or invalid positive $key"
        }
        $pair.positive.value=1
        $pair.negative.value=$null
        Check (!(Test-SuiteControls $m)) "no negative $key"
        $pair.negative.value=0
    }
    if ($Luau) {
        foreach ($case in @(
            @('IS_ENTITY_IN_WATER','omit'),@('IS_PED_ON_VEHICLE','throw'),@('GET_INTERIOR_FROM_ENTITY','throw'),
            @('IS_LOAD_SCENE_LOADED','timeout'),@('GET_ENTITY_COORDS','omit'),
            @('CREATE_CAMERA_WITH_PARAMS','throw'),@('SET_CAM_ACTIVE','throw'),@('SET_CAM_COORD','throw'),
            @('GET_FINAL_RENDERED_CAM_COORD','omit'),@('IS_CAM_RENDERING','throw'),@('CLEAR_WEATHER_TYPE_PERSIST','throw'),
            @('SET_CAM_ROT','throw'),@('SET_CAM_FOV','throw'),@('RENDER_SCRIPT_CAMS','throw'),@('_GET_WEATHER_TYPE_FROZEN','zero'),
            @('GET_FINAL_RENDERED_CAM_FOV','omit'),@('GET_ENTITY_HEIGHT_ABOVE_GROUND','omit'),
            @('GET_ENTITY_HEIGHT_ABOVE_GROUND','high'),@('PLACE_ENTITY_ON_GROUND_PROPERLY','omit'),
            @('IS_ENTITY_IN_WATER','positive')
        )) {
            Test-LuauRoute (Get-SuiteRoute $m $src $path $height $policy) $height.Segments[0] $case[0] $case[1]
        }
    }
    $root93=$tmp
    Copy-Item "$tmp\generated\survey.scenario" "$tmp\survey.scenario"
    $survey=Read-Scenario "$tmp\survey.scenario"
    if ($Luau) {
        Test-LuauRoute (Get-SuiteRoute $m $src $path $survey $policy) $survey.Segments[0] 'GET_ENTITY_HEIGHT_ABOVE_GROUND' noGround
        Test-LuauRoute (Get-SuiteRoute $m $src $path $survey $policy) $survey.Segments[1] '' abort
        Test-LuauRoute (Get-SuiteRoute $m $src $path $survey $policy) $survey.Segments[1] '' void
        Test-LuauRoute (Get-SuiteRoute $m $src $path $survey $policy) $survey.Segments[0] RENDER_SCRIPT_CAMS release
    }
    Check ($survey.Segments.Count -eq 2 -and $survey.Segments[1].Settle -eq 30) 'multi-point survey'
    $survey.Segments[1].Seconds=20
    Reject { Get-SuiteRoute $m $src $path $survey $policy } 'invalid 30'
    $survey.Segments[1].Seconds=30
    $survey.Name='s93-scout-other'
    Reject { Get-SuiteRoute $m $src $path $survey $policy } 'header'
    $flightPath="$src\low-flyover.scenario"
    $fly=Read-Scenario $flightPath
    $fly.Name='s93-scout-flight'
    Check ((Get-SuiteRoute $m $src $flightPath $fly $policy).Kind -eq 'flyover') 'scout motion'
    if ($Luau) {
        Test-LuauRoute (Get-SuiteRoute $m $src $flightPath $fly $policy) $fly.Segments[0]
        Test-LuauRoute (Get-SuiteRoute $m $src $flightPath $fly $policy) $fly.Segments[0] RENDER_SCRIPT_CAMS release
        Test-LuauRoute (Get-SuiteRoute $m $src $flightPath $fly $policy) $fly.Segments[0] DESTROY_CAM throw
    }
    Reject { Get-SuiteRoute $m $src $flightPath $fly $policy -ProvenOnly } 'placement scout'
    $fly.Segments[0].Route.Speed=20
    Reject { Get-SuiteRoute $m $src $flightPath $fly $policy } 'corridor'
    foreach ($action in 'Plan','Check') {
        $command="& '$Here\suite.ps1' $action -Scene house"
        Set-Content "$tmp\wrapper.ps1" $command -Encoding ascii
        $ErrorActionPreference='Continue'
        $result= & powershell -NoProfile -ExecutionPolicy Bypass -File "$tmp\wrapper.ps1" 2>$null
        $ErrorActionPreference='Stop'
        Check ($LASTEXITCODE -ne 0) "wrapper refusal $action"
    }
    foreach ($entry in $m.scenes) {
        $id=$entry.id; $path="$tmp\$id.scenario"
        $draft=Get-Content -Raw -LiteralPath "$src\$id.scenario"
        $resolved=$draft -replace 'teleport <.+>','teleport 0 0 0 0' -replace '<recorded .+>','10 stick l 0 0' -replace '<lead-in-.+>','0 0 0' -replace '<beyond-end-.+>','0 1200 0'
        Set-Content -LiteralPath $path -Value $resolved -Encoding ascii
        $sc=Read-Scenario $path
        $entry.scenario_sha256=$sc.Sha
        $entry.pins=@(@(0,0,0),@(100,0,0),@(200,0,0),@(300,0,0))
        if ($entry.kind -eq 'on-foot') { $entry.pins=@(,(0,0,0))*4 }
        if ($entry.kind -eq 'drive') { $entry.door=@(0,0,0,90) }
        if ($entry.seat) { $entry.setup=@('0 press Y 100'); $entry.model=$model }
        $entry.heading_deg=90
        $entry.getters_confirmed=$true
        $entry.camera=@(0,0,60)
        $entry.headings_deg=@(90,90,90,90)
        if ($entry.seat) { $entry.vehicle_confirmed=$true; $entry.control_hash=123 }
        $route=Get-SuiteRoute $m $tmp $path $sc $policy
        $lua=Get-SuiteLua $route $sc.Segments[0]
        Check ($lua -notmatch '@\w+@' -and !$route.Scout -and $lua.Contains($route.Nonce)) "render $id"
        if ($Luau -and $id -eq 'house') { Test-LuauRoute $route $sc.Segments[0] }
        if ($Luau -and $id -eq 'low-flyover') {
            $entry.heading_deg=0
            Test-LuauRoute $route $sc.Segments[0]
            $entry.heading_deg=90
        }
        if ($Luau -and $id -eq 'water') {
            $sc.Name='s93-scout-replay-water'
            $entry.task=@(10,20,30,4); $entry.setup=@(); $sc.Segments[0].Steps=@()
            Test-LuauRoute (Get-SuiteRoute $m $tmp $path $sc $policy) $sc.Segments[0]
            $entry.task=$null; $entry.setup=@('0 press Y 100')
        }
        if ($id -eq 'house') {
            $m.'getters-confirmed'.water.positive.value=0
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy -Single } 'positive and negative'
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'positive and negative'
            $m.'getters-confirmed'.water.positive.value=1
        }
        if ($id -eq 'city') {
            Check ($lua.Contains('START_YAW = false, 90')) 'heading remains in degrees'
            $sc.Segments[0].Teleport[3]=90
            $rendered=Get-SuiteLua $route $sc.Segments[0]
            Check ($rendered.Contains('{ 0.0, 0.0, 0.0, 1.5708 }, {0,0,0,1.570796')) 'teleport and door radians'
            foreach ($bad in $model.ToLowerInvariant(),'123','0x123', '0x6B13B6B43F95985Z') {
                $entry.model=$bad
                Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'driver setup'
            }
            $entry.model=$model
            $entry.task=@(10,20,30,4)
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'without replay'
            $entry.setup=@()
            $sc.Segments[0].Steps=@()
            $auto=Get-SuiteRoute $m $tmp $path $sc $policy
            Check ((Get-SuiteLua $auto $sc.Segments[0]).Contains('false, {10,20,30,4}, 123')) 'task opt in'
            if ($Luau) {
                Test-LuauRoute $auto $sc.Segments[0]
                $sc.Name='s93-scout-replay-city'
                foreach ($fault in 'GET_CLOSEST_VEHICLE','GET_PED_IN_VEHICLE_SEAT','GET_ENTITY_SPEED','TASK_WARP_PED_INTO_VEHICLE','SET_VEHICLE_ON_GROUND_PROPERLY','TASK_VEHICLE_DRIVE_STRAIGHT_TO_POINT') {
                    Test-LuauRoute (Get-SuiteRoute $m $tmp $path $sc $policy) $sc.Segments[0] $fault
                }
                $sc.Name='s93-v1-city'
            }
            $entry.vehicle_confirmed=$false
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'unconfirmed'
            $entry.vehicle_confirmed=$true
            $entry.task=$null
            $entry.setup=@('0 press Y 100')
            $sc.Name='s93-scout-replay-city'
            Check ((Get-SuiteRoute $m $tmp $path $sc $policy).Setup.Count -eq 1) 'manual drive after boarding'
            $sc=Read-Scenario $path
            $entry.pins[1]=@(0,0,0)
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'overlap'
            $entry.pins[1]=@(100,0,0)
            $entry.setup=@('1 trigger x 1')
            Reject { Get-SuiteRoute $m $tmp $path $sc $policy } 'neither'
            $entry.setup=@('0 press Y 100')
        }
    }
    $m | ConvertTo-Json -Depth 10 | Set-Content "$tmp\routes.json"
    $reporter="$tmp\stub.txt"
    Set-Content $reporter 'vicity-eligibility/2' -Encoding ascii
    $Job="$tmp\job"
    $cfg=[ordered]@{name='job';size='Smoke3';lane='warm';pairs=1;seed='a'*64;save='b'*64;reporter=Get-Sha256 $reporter
        a="$tmp\A\vicity-engine.exe";b="$tmp\B\vicity-engine.exe";cache="$tmp\seeded";repeat=$false;shot=$false}
    [IO.File]::WriteAllText($cfg.b,'old build')
    Reject { New-Matrix $cfg } 'cannot report Present outcome'
    [IO.File]::WriteAllText($cfg.b,'B Present did not plainly succeed')
    [IO.File]::WriteAllText("$tmp\B\shader-replace\Z",'def')
    Reject { New-Matrix $cfg } 'replacement digest differs'
    [IO.File]::WriteAllText("$tmp\B\shader-replace\Z",'abc')
    # Reproduce the actual refusal: good digest, four pins, unconfirmed
    # getters. Exercise -File, a dot-sourcing wrapper and isolated Check.
    $cli="$tmp\cli"
    $defs="$cli\scenarios\suite-v1"
    New-Item -ItemType Directory $defs | Out-Null
    foreach ($item in 'suite.ps1','gate.ps1','activity-check.ps1') { Copy-Item "$Here\$item" $cli }
    Copy-Item $LaneFile "$cli\suite-lane.local.json"
    Copy-Item "$tmp\house.scenario" $defs
    $draftPlan=Get-Content -Raw "$tmp\routes.json" | ConvertFrom-Json
    $draftPlan.getters_confirmed=$false
    $draftPlan.scenes[0].getters_confirmed=$false
    $draftPlan | ConvertTo-Json -Depth 10 | Set-Content "$defs\routes.json"
    $planArgs="Plan -Job $Job -A $($cfg.a) -B $($cfg.b) -Cache $($cfg.cache) -SeedSha $($cfg.seed) -SaveSha $($cfg.save) -ReporterSha $($cfg.reporter)"
    $prefix="-NoProfile -ExecutionPolicy Bypass -File"
    $refusal=& cmd.exe /c "powershell $prefix $cli\suite.ps1 $planArgs 2>&1"
    Check ($LASTEXITCODE -eq 1 -and @($refusal).Count -eq 1 -and $refusal -match '4 pins, scene confirmed=False') "explicit plan refusal $refusal"
    Set-Content "$tmp\wrapper.ps1" @(". '$cli\suite.ps1'","& '$cli\suite.ps1' $planArgs") -Encoding ascii
    $refusal=& cmd.exe /c "powershell $prefix $tmp\wrapper.ps1 2>&1"
    Check ($LASTEXITCODE -ne 0 -and ($refusal -join ' ') -match 'unresolved or invalid route house') 'nested plan fails'
    $draftPlan.scenes[0].getters_confirmed=$true
    $draftPlan | ConvertTo-Json -Depth 10 | Set-Content "$defs\routes.json"
    $one=& powershell -NoProfile -ExecutionPolicy Bypass -File "$cli\suite.ps1" Check -Scene house
    Check ($LASTEXITCODE -eq 0 -and $one -match 'diagnostic only') 'per-scene check without other files or master confirmation'
    $plan=New-Matrix $cfg
    Check ($plan.lane_sha256 -ceq $policy.Sha -and $plan.replacement_sha256 -ceq $policy.Replacement) 'plan pins both digests'
    Check (($plan.rows.side -join '') -eq 'ABBAAB' -and $plan.rows.Count -eq 6) 'Smoke3 order'
    $cfg.size='Full7'
    $plan=New-Matrix $cfg
    Check ($plan.rows.Count -eq 14 -and $plan.rows[-1].id -eq 'water') 'Full7 order'
    $json=$plan | ConvertTo-Json -Depth 10
    $saved=$json | ConvertFrom-Json
    Check (((New-Matrix $saved.config) | ConvertTo-Json -Depth 10) -ceq $json) 'manifest roundtrip'
    $seg=$sc.Segments[0]
    Receive-SuiteEvent $r 'S93 run=old seq=1 tick_ms=1 event=setup' 0
    Check ($r.Stage -eq 0) 'ignore stale'
    function EventLine($event) { "S93 run=$($r.Nonce) seq=$($r.Seq+1) tick_ms=1 event=$event" }
    foreach ($ev in 'setup','world_done max_load_ms=500') { Receive-SuiteEvent $r (EventLine $ev) 1 }
    $r.Kind='flyover'
    Reject { Receive-SuiteEvent $r (EventLine 'view_ready fallback') 2 } 'fallback'
    Receive-SuiteEvent $r (EventLine $readyView.Replace('created_cam=0','created_cam=1')) 2
    Reject { Receive-SuiteEvent $r (EventLine 'view_ready') 2 } 'view_ready'
    Receive-SuiteEvent $r (EventLine 'motion_ready') 3
    Check ($r.Ready -eq 3 -and $notes[-1] -match 'route ready:') 'ready receipt'
    $r.Last=6
    Check ((Get-SuitePhase $r guard 5.9 6) -eq 'guard') 'before lead-in'
    Check ((Get-SuitePhase $r guard 6 6) -eq 'settle') 'three seconds from receipt'
    Reject { Get-SuitePhase $r prepare 6 5 } 'timeout'
    Reject { Get-SuitePhase $r guard 6.5 6 } 'late'
    Reject { Get-SuitePhase $r segment 7 6 } 'stale'
    Reject { Receive-SuiteEvent $r (EventLine 'release') 4 } 'early'
    $liveFile="$tmp\pad.txt"
    [IO.File]::WriteAllText($liveFile,'')
    Send-SuitePad $r 'press A'
    Send-SuitePad $r 'trigger r 0.55'
    Reset-SuitePad $r
    $parsed=@($r.Pad | ForEach-Object { "input live: $_" -replace 'press A$','press A 150 ms' })
    Assert-SuitePad $r $parsed
    Reject { Assert-SuitePad $r $parsed[0..4] } 'missing'
    $parsed[2]='input live: skipped'
    Reject { Assert-SuitePad $r $parsed } 'skip'
    [IO.File]::AppendAllText($liveFile,'partial')
    Reject { Reset-SuitePad $r } 'partial'
    Check ($r.Pad.Count -eq 7) 'failed append does not advance'
    $row=$plan.rows[0]; $dir="$tmp\run"
    $batch=@('t batch start job','t game lock held',"t starting $($row.line)","t done $($row.label) exit=0 PASS fps=1 dir=run",'t game lock released','t batch end')
    $s=@{verdict='PASS';exit=@{code='0x00000000';requested_by_gate=$true}}
    $runner="gate: $dir`nexit 0"
    Assert-Terminal $s $runner '' $batch $row $dir
    Reject { Assert-Terminal $s "gate: $dir`nexit 3" '' $batch $row $dir } 'runner'
    Reject { Assert-Terminal $s "PASS`nRESTORE FAILED`ngate: $dir`nexit 3" '' $batch $row $dir } 'restoration'
    # Batch STOP is checked between rows. Even PASS plus a clean lock release
    # cannot admit a batch that was stopped before the next row.
    $stopped=$batch[0..3]+@('t STOP file present: batch ends')+$batch[4..5]
    Reject { Assert-Terminal $s $runner '' $stopped $row $dir } 'batch'
    Reject { Assert-Terminal $s $runner '' ($batch+$batch) $row $dir } 'batch'
    $start=[DateTimeOffset]::Parse('2026-01-01T12:00:00Z')
    $nonce='a'*32
    # Fill the actual Luau templates at their maximum widths without running VISE.
    function Format-Template($template,$values) {
        $parts=$template -split '%[sd]'
        Check ($parts.Count -eq $values.Count+1) "template field count $template vs $($values.Count)"
        $out=$parts[0]
        for ($i=0;$i -lt $values.Count;$i++) { $out+=[string]$values[$i]+$parts[$i+1] }
        $out
    }
    $body=[regex]::Match($lua,'emit\("sample",string.format\("([^"]+)"').Groups[1].Value
    $header=[regex]::Match($lua,'local line = string.format\("([^"]+)"').Groups[1].Value
    $min='-100000.000'
    $detail=Format-Template $body @($min,$min,$min,'359.99','1000.00','hour=23 minute=59','vehicle','unknown',$model)
    $longest=Format-Template $header @($nonce,'999999999','999999999','sample',$detail)
    Check ($longest.Length -eq 224 -and $longest.Length -lt 256 -and $longest -cnotmatch '[^ -~]') 'printable sample fits VISE'
    $state=@{Nonce=$nonce;Seq=999999998;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    Receive-SuiteEvent $state "[INFO] $longest" 1
    Check ($state.Last -eq 1) 'worst case accepted'
    foreach ($bad in $longest.Substring(0,$longest.IndexOf('sample')+3),$longest.Substring(0,$longest.Length-1),"$longest$([char]0)",$longest.Replace('model=',"model=$([char]127)"),
        $longest.Replace(" x=$min",''),$longest.Replace(" y=$min",''),$longest.Replace(" z=$min",'')) {
        Reject { Receive-SuiteEvent $state $bad 2 } '^truncated trace$'
    }
    Check ($state.Last -eq 1) 'bad sample never refreshes trace'
    $maxPlaced=[regex]::Match($lua,'emit\("probe",string.format\("(placed [^"]+xy=[^"]+)"').Groups[1].Value
    $maxProbe=[regex]::Match($lua,'local detail = string.format\("([^"]+)"').Groups[1].Value+' ok=%d'
    $maxReady=[regex]::Match($lua,'emit\("view_ready",string.format\("([^"]+)"').Groups[1].Value
    $maxView=[regex]::Match($lua,'emit\("view",string.format\("([^"]+)"').Groups[1].Value
    $maxSurface=[regex]::Match($lua,'emit\("surface",string.format\("([^"]+)"').Groups[1].Value
    $maxCamera=[regex]::Match($lua,'emit\("camera",string.format\("([^"]+)"').Groups[1].Value
    $vector=('number:-1.23456789e+100,'*3).TrimEnd(',')
    foreach ($bodyText in @(
        (Format-Template $maxPlaced (@($min)*6+@('300000.000','-200000.000','hour=23 minute=59')))
        (Format-Template $maxProbe @('ENTITY::GET_ENTITY_SPEED_VECTOR','h,b->v3','m/s',$vector,1))
        (Format-Template $maxReady @(1,1,1,'359.99','-180.00','-89.00','180.00',1,$min,$min,$min))
        (Format-Template $maxView @('359.99','-180.00','180.00',1,4294967295,4294967295,'EXTRASUNNY',1,'-1.23456e-100','-100.000',1,999999999,1))
        (Format-Template $maxSurface @(('a'*32),2147483647,0,0,1,0,-99,$min,1,1,'-1.000',2147483647))
        (Format-Template $maxCamera @('activated',$min,$min,$min,'-180.00',1,1,1,'359.99','-180.00','180.00'))
    )) {
        $full=Format-Template $header @($nonce,'999999999','999999999','surface',$bodyText)
        Check ($full.Length -le 256) "trace budget $full"
    }
    $sampleExample=(Select-String '^S93 run=' "$Here\README.md").Line
    foreach ($form in $sample,$sample.Replace('yaw=0.00','yaw=-0.00'),$sample.Replace('x=0.000','x=-0.000'),
        ($sample -replace 'yaw=0.00 speed=1.00 hour=12 minute=0','yaw=? speed=? hour=? minute=?' -replace 'vehicle driver=1 model=.*','ped driver=unknown model=unknown'),
        ($sampleExample -replace '^.*event=','')) {
        $fakeState=@{Nonce=$nonce;Seq=0;Tick=0;Trace=New-Object Collections.Generic.List[string]}
        foreach ($part in $view,$surface,$form) { Receive-SuiteEvent $fakeState "S93 run=$nonce seq=$($fakeState.Seq+1) tick_ms=1 event=$part" 1 }
        $framesOut=@(Read-SuiteFrames $fakeState.Trace $nonce)
        Check ($framesOut.Count -eq 1 -and $framesOut[0].fields.x) "both parsers $form"
    }
    foreach ($bad in 'hour=99','minute=60','speed=1000.01') {
        $wrong=$sample -replace (($bad.Split('=')[0])+'=\S+'),$bad
        Reject { Read-SuiteSample $wrong.Substring(6) } 'truncated trace'
    }
    foreach ($native in 'PED::IS_PED_ON_VEHICLE','ENTITY::IS_ENTITY_IN_WATER','CAMERA::SET_CAM_FOV') {
        $lost="S93 run=$nonce seq=1 tick_ms=1 event=probe $native=unavailable ok=0"
        $live=@{Nonce=$nonce;Scout=$true;Trace=New-Object Collections.Generic.List[string]}
        Receive-SuiteEvent $live $lost 1
        Check ($live.Seq -eq 1 -and !(Read-SuiteFrames $live.Trace $nonce -Scout)) 'unavailable separate from truncated'
        Reject { Read-SuiteFrames $live.Trace $nonce } 'unavailable'
        Reject { Receive-SuiteEvent @{Nonce=$nonce;Trace=New-Object Collections.Generic.List[string]} $lost 1 } 'unavailable'
        $cutLine=$lost.Replace('seq=1','seq=2')
        Reject { Receive-SuiteEvent $live $cutLine.Substring(0,$cutLine.Length-1) 1 } 'truncated trace'
        Reject { Read-SuiteFrames $live.Trace $nonce -Scout } 'truncated trace'
    }
    foreach ($key in 'prev','next','fov') {
        $negative=$view.Replace("$key=","$key=-")
        $live=@{Nonce=$nonce;Scout=$true;Trace=New-Object Collections.Generic.List[string]}
        foreach ($part in $negative,$surface,$sample) {
            Receive-SuiteEvent $live "S93 run=$nonce seq=$($live.Seq+1) tick_ms=1 event=$part" 1
        }
        Check ((Read-SuiteFrames $live.Trace $nonce -Scout).view.$key -eq '?') "negative $key unavailable"
    }
    $missing=$sample.Replace('x=0.000','x=?')
    Reject { Receive-SuiteEvent $fakeState "S93 run=$nonce seq=4 tick_ms=1 event=$missing" 2 } 'missing position'
    Check ($fakeState.Trace.Count -eq 4 -and $fakeState.Seq -eq 3) 'preserve rejected sample'
    Reject { Read-SuiteFrames $fakeState.Trace $nonce } 'missing position'
    Reject { Receive-SuiteEvent $fakeState "S93 run=$nonce seq=4 tick_ms=1 event=sam" 2 } 'truncated trace'
    Check ($fakeState.Trace[-1].EndsWith('event=sam')) 'preserve rejected header'
    $unknownClock=' placed x=0.000 y=0.000 z=0.000 req_x=0.000 req_y=0.000 req_z=0.000 d=0.000 hour=? minute=?'
    Check (Read-SuiteObservation probe $unknownClock -ProvenOnly) 'unknown proven clock preserved'
    $optional=@{Nonce=$nonce;Seq=0;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    foreach ($part in 'CAMERA::DESTROY_CAM=unavailable ok=0','release failed DESTROY_CAM done') {
        $optional.Scout=$true
        Receive-SuiteEvent $optional "S93 run=$nonce seq=$($optional.Seq+1) tick_ms=1 event=probe $part" 1
    }
    Reject { Read-SuiteFrames $optional.Trace $nonce } 'DESTROY_CAM'
    Reject { Read-SuiteObservation probe ' placed x=0.' } 'truncated'
    $seq=0
    $trace=@(foreach ($i in -4..302) {
        $at=$start.AddMilliseconds(100*$i).UtcDateTime.ToString('o')
        $what=if ($i -lt 0) { @('setup','world_done max_load_ms=500',$readyView,'motion_ready')[$i+4] }
            elseif ($i -eq 302) { 'release' } else { $sample.Replace('x=0.',"x=$i.") }
        if ($i -in (0..301)) {
            "$at S93 run=$nonce seq=$((++$seq)) tick_ms=$($i+5) event=$view"
            $ground=if ($i -gt 1) { $surface.Replace('0.550','0.000') } else { $surface }
            "$at S93 run=$nonce seq=$((++$seq)) tick_ms=$($i+5) event=$ground"
        }
        "$at S93 run=$nonce seq=$((++$seq)) tick_ms=$($i+5) event=$what"
    })
    $trace+@('invalid') | Set-Content "$tmp\s93.log"
    Reject { Get-SuiteGetters $tmp } 'invalid trace header'
    $positive=$trace -replace "run=$nonce","run=$('c'*32)" -replace 'interior=0 water=0 oncar=0','interior=12 water=1 oncar=1'
    $trace+$positive | Set-Content "$tmp\s93.log"
    $evidence=@(Get-SuiteGetters $tmp)
    Check ($evidence -match '^weather CLEAR -> 3476688673 consistent=True$') 'weather table across visits'
    Check (($evidence -match '^surface.interior values=0,12 both=True') -and
        (Test-SuiteControls ($evidence[-1] | ConvertFrom-Json))) 'distinct measured visits produce candidate record'
    $trace+($positive -replace 'water=1','water=?') | Set-Content "$tmp\s93.log"
    $evidence=@(Get-SuiteGetters $tmp)
    Check (($evidence -match '^surface.water values=0 both=False') -and
        !(Test-SuiteControls ($evidence[-1] | ConvertFrom-Json))) 'unavailable never fills a control'
    $entry=$m.scenes[1]
    $entry.heading_deg=0; $entry.headings_deg=@(0,0,0,0)
    $m.scenes[5].heading_deg=0; $m.scenes[5].headings_deg=@(0,0,0,0)
    Assert-Trace $trace $nonce $entry $start $start.AddSeconds(30)
    foreach ($wrong in '0','42','794157758') {
        Reject { Assert-Trace ($trace -replace '3476688673',$wrong) $nonce $entry $start $start.AddSeconds(30) } 'weather identity'
    }
    foreach ($name in 'CLEAR','RAIN','THUNDER') {
        foreach ($id in '0','42','3476688673','794157758') {
            $table=@{}
            Add-SuiteWeather $table $name @{weather=$name;tracking='1';prev=$id;next=$id;frozen='1'}
            $valid=($name -eq 'CLEAR' -and $id -eq '3476688673') -or ($name -eq 'RAIN' -and $id -eq '794157758')
            Check ($table[$name].invalid -ne $valid) "single weather $name $id"
        }
    }
    foreach ($mutation in @(
        @('fov=60.00','fov=-1.00','camera'),@('prev=3476688673','prev=-1','weather'),
        @('prev=3476688673 next=3476688673','prev=? next=?','weather'),@('oncar=0','oncar=?','surface'),
        @('pitch=0.00','pitch=2.01','camera'),@('fov=60.00','fov=61.01','camera'),
        @('view yaw=0.00','view yaw=357.99','camera'),@('next=3476688673','next=2','weather'),@('frozen=1 rain','frozen=0 rain','weather'),
        @('applied=1','applied=0','camera'),@('prev=3476688673','prev=2','weather'),
        @('seat=-1','seat=0','seat'),@('minute=0','minute=1','clock'),
        @('interior=0','interior=1','interior'),@('loaded=1','loaded=0','load'),
        @('rt=0.550','rt=0.000','response'),@('rt=0.000','rt=0.550','response'),
        @('x=100.000 y=0.000 z=0.000 yaw=0.00','x=100.000 y=0.000 z=0.000 yaw=5.01','heading|camera')
    )) {
        Reject { Assert-Trace ($trace -replace $mutation[0],$mutation[1]) $nonce $entry $start $start.AddSeconds(30) } $mutation[2]
    }
    $cardRun=@{Nonce=$nonce;StartUtc=$start.UtcDateTime.ToString('o');EndUtc=$start.AddSeconds(30).UtcDateTime.ToString('o')
        Points=@(@{Name='trial';Time=@(12,0);Weather='CLEAR'});Trace=($trace -replace 'pitch=0.00','pitch=-8.00');Stage=5;Visits=@();Kind='drive';Entry=$entry}
    Save-SuiteCards $cardRun $tmp
    $card=Get-Content -Raw "$tmp\s93-trial.json" | ConvertFrom-Json
    Check ($card.pins.Count -eq 4 -and $card.pins[2].sample.x -eq '200.000' -and !$card.issues.Count) "moving card $($card.issues)"
    Check ($card.cameraConfirmed -and $card.weatherConfirmed) 'four good pins'
    $limit=Read-SuiteObservation view ($view.Substring(4).Replace('yaw=0.00','yaw=358.00').Replace('pitch=0.00','pitch=-2.00').Replace('fov=60.00','fov=61.00').Replace('active=1','active=?'))
    Check ((Test-SuiteCamera $limit 0 0 60 $false) -and !(Test-SuiteCamera $limit 0 0 60 $true)) 'circular, pitch and FOV limits, active only on flight'
    Check (!(Test-SuiteRain $limit RAIN)) 'zero rain'
    $limit.rain='1e-06'; $limit.wet='?'
    Check (Test-SuiteRain $limit RAIN) 'positive rain without wetness threshold'
    foreach ($pin in 0,57,100,200,300) {
        $drift=$cardRun.Clone()
        $drift.Trace=$cardRun.Trace.Clone()
        $index=4+3*$pin
        $drift.Trace[$index]=$drift.Trace[$index].Replace('pitch=-8.00','pitch=-5.99').Replace('next=3476688673','next=2')
        Save-SuiteCards $drift $tmp
        $badCard=Get-Content -Raw "$tmp\s93-trial.json" | ConvertFrom-Json
        Check (!$badCard.cameraConfirmed -and !$badCard.weatherConfirmed -and $badCard.pins.Count -eq 4) "pin drift $pin"
    }
    # Repeated coordinates, distinct nonces. Even an in-tolerance 0.01
    # degree difference at one corresponding pin must fail both cards.
    $pairRun=$cardRun.Clone()
    $pairRun.Kind='on-foot'
    $pairRun.Points=@(foreach ($label in 'yard','yard2') {
        @{Name=$label;Time=@(12,0);Weather='CLEAR';Teleport=@(0,0,1,0)}
    })
    $pairRun.Visits=@($cardRun.Clone())
    $pairRun.Nonce='d'*32
    function With-Camera($lines,[switch]$Flight) {
        $n=0; $x=0
        foreach ($line in $lines) {
            $line=$line -replace 'created_cam=0','created_cam=1' -replace 'actor=vehicle','actor=ped' -replace 'frozen=1$','frozen=1 cx=0.000 cy=0.000 cz=1.500'
            if ($line -match 'event=view ') {
                $read=if ($Flight) { $camera.Replace('x=0.000',"x=$x.000") } else { $camera }
                ($line -replace 'event=view .*',"event=$read") -replace 'seq=\d+',"seq=$((++$n))"
                $x++
            }
            $line -replace 'seq=\d+',"seq=$((++$n))"
        }
    }
    $first=@(With-Camera $cardRun.Trace)
    $second=$first -replace "run=$nonce","run=$($pairRun.Nonce)"
    function Test-PairCards($repeat,$camera,$weather,$reason) {
        $pairRun.Trace=$first+$repeat
        Save-SuiteCards $pairRun $tmp
        foreach ($label in 'yard','yard2') {
            $result=Get-Content "$tmp\s93-$label.json" -Raw | ConvertFrom-Json
            Check ($result.cameraConfirmed -eq $camera -and $result.weatherConfirmed -eq $weather) "$label $reason $($result.issues)"
        }
    }
    Test-PairCards $second $true $true 'equal visits'
    Test-PairCards ($second -replace 'params x=0.000','params x=0.001') $false $true 'different rendered position'
    $single=$cardRun.Clone()
    $single.Trace=$cardRun.Trace -replace '3476688673','0'
    Save-SuiteCards $single $tmp
    Check (!(Get-Content "$tmp\s93-trial.json" -Raw | ConvertFrom-Json).weatherConfirmed) 'stable zero single name survey'
    foreach ($mutation in @(@('x=0.000','x=0.001'),@('x=0.000','x=?'),@('enabled=1','enabled=0'),@('roll=0.00','roll=0.01'))) {
        $shift=$second.Clone()
        $shift[124]=$shift[124].Replace($mutation[0],$mutation[1])
        $pairRun.Trace=$first+$shift
        Save-SuiteCards $pairRun $tmp
        Check (!(Get-Content "$tmp\s93-yard2.json" -Raw | ConvertFrom-Json).cameraConfirmed) "between pins $mutation"
    }
    $mismatch=$second.Clone()
    $mismatch[405]=$mismatch[405].Replace('pitch=-8.00','pitch=-8.01')
    Test-PairCards $mismatch $false $true 'repeat drift'
    Test-PairCards ($second -replace 'prev=3476688673 next=3476688673','prev=794157758 next=794157758') $true $false 'name changed identity'
    $pairRun.Points[1].Weather='RAIN'
    $rain=$second -replace 'weather=CLEAR','weather=RAIN' -replace 'rain=0.000','rain=0.4'
    Test-PairCards $rain $true $false 'different names shared identity'
    $rain=$rain -replace 'prev=3476688673 next=3476688673','prev=794157758 next=794157758'
    Test-PairCards $rain $true $true 'distinct names'
    $rain[125]=$rain[125].Replace('rain=0.4','rain=0.2')
    $first+$rain | Set-Content "$tmp\s93.log"
    $evidence=@(Get-SuiteGetters $tmp)
    Check (($evidence -match '^weather RAIN -> 794157758 consistent=True$') -and ($evidence -match '^view.rain .*both=True')) 'varying positive rain and dry control'
    $rain[125]=$rain[125].Replace('rain=0.2','rain=0')
    $pairRun.Trace=$first+$rain
    Save-SuiteCards $pairRun $tmp
    $cut=Get-Content "$tmp\s93-yard2.json" -Raw | ConvertFrom-Json
    Check (!$cut.weatherConfirmed -and $cut.weatherIdentityConfirmed -and $cut.issues -notcontains 'environment') 'rain loss independent of Gate A'
    Check ($cut.rainCut.lastPositive.rain -eq '0.4' -and $cut.rainCut.firstZero.rain -eq '0' -and
        $cut.rainCut.firstZero.age_ms -eq 20000 -and $cut.rainCut.firstZero.camera[2] -eq '1.500') 'paired rain cut'
    $clear=$first.Clone()
    $clear[805]=$clear[805].Replace('rain=0.000','rain=0.001')
    $pairRun.Trace=$clear+$rain
    Save-SuiteCards $pairRun $tmp
    Check (!(Get-Content "$tmp\s93-yard.json" -Raw | ConvertFrom-Json).weatherConfirmed) 'CLEAR positive rain refused'
    $drift=$trace.Clone()
    $drift[94]=$drift[94].Replace('prev=3476688673 next=3476688673','prev=7 next=7')
    Reject { Assert-Trace $drift $nonce $entry $start $start.AddSeconds(30) } 'weather identity'
    $settle=$trace.Clone()
    foreach ($j in 4..6) { $settle[$j]=$settle[$j].Replace($start.UtcDateTime.ToString('o'),$start.AddMilliseconds(-10).UtcDateTime.ToString('o')) }
    $settle[4]=$settle[4].Replace('prev=3476688673 next=3476688673','prev=7 next=7')
    Reject { Assert-Trace $settle $nonce $entry $start $start.AddSeconds(30) } 'weather identity'
    $held=$first.Clone()
    $held[125]=$held[125].Replace('fov=60.00','fov=61.01')
    $pairRun.Trace=$held+$rain
    Save-SuiteCards $pairRun $tmp
    Check (!(Get-Content "$tmp\s93-yard.json" -Raw | ConvertFrom-Json).cameraConfirmed) 'held camera drift between pins'
    $foot=$cardRun.Clone()
    $foot.Kind='on-foot'; $foot.ControlsOK=$true
    $foot.Points=@(@{Name='foot';Time=@(12,0);Weather='CLEAR';Teleport=@(0,0,999,0)},@{Name='absent'})
    foreach ($case in @(
        @('water=0','water=1','in water'),@('oncar=0','oncar=1','on vehicle'),
        @('loaded=1','loaded=0','blank or unstreamed'),@('water=0','water=?','unknown'),
        @('ground=0.000','ground=?','unknown'),@('loaded=1','loaded=?','unknown'),
        @('snap=1','snap=?','ok'),@('water=0','water=0','ok')
    )) {
        $foot.Trace=$cardRun.Trace -replace 'actor=vehicle','actor=ped' -replace $case[0],$case[1]
        Save-SuiteCards $foot $tmp
        $result=Get-Content "$tmp\s93-foot.json" -Raw | ConvertFrom-Json
        Check ($result.classification -eq $case[2] -and $result.pins.Count -eq 4 -and !$result.validated) "surface card $case $($result.issues)"
    }
    $foot.ControlsOK=$false
    Save-SuiteCards $foot $tmp
    Check ((Get-Content "$tmp\s93-foot.json" -Raw | ConvertFrom-Json).classification -eq 'unknown') 'no ok by defaults'
    Check ((Get-Content "$tmp\s93-absent.json" -Raw | ConvertFrom-Json).issues -contains 'unvisited') 'unvisited preserved'
    Reject { Assert-Trace ($trace -replace 'max_load_ms=500','max_load_ms=20000') $nonce $entry $start $start.AddSeconds(30) } 'collision/load timeout'
    Reject { Assert-Trace ($trace -replace 'driver=1','driver=0') $nonce $entry $start $start.AddSeconds(30) } 'seat'
    Reject { Assert-Trace ($trace -replace 'x=100.000 ','x=0.000 ') $nonce $entry $start $start.AddSeconds(30) } 'checkpoint.*receipt time.*sampling artefact.*radius'
    Reject { Assert-Trace ($trace -replace 'actor=vehicle','actor=ped') $nonce $entry $start $start.AddSeconds(30) } 'seat'
    Reject { Assert-Trace ($trace -replace 'actor=vehicle','actor=vehicle indoors=true') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace ' z=0.000','') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace 'model=0x',"model=$([char]0)0x") $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    Reject { Assert-Trace ($trace -replace 'event=sample .*','event=sam') $nonce $entry $start $start.AddSeconds(30) } 'truncated trace'
    $flight=@(With-Camera $trace -Flight)
    Assert-Trace $flight $nonce $m.scenes[5] $start $start.AddSeconds(30)
    Reject { Assert-Trace ($flight -replace '3476688673','794157758') $nonce $m.scenes[5] $start $start.AddSeconds(30) } 'weather identity'
    Reject { Assert-Trace ($flight -replace 'params x=100.000','params x=102.000') $nonce $m.scenes[5] $start $start.AddSeconds(30) } 'camera'
    Reject { Assert-Trace ($flight -replace 'created_cam=1','created_cam=unknown') $nonce $m.scenes[5] $start $start.AddSeconds(30) } 'missing camera'
    $span=@{name='city';duration_ms=30000;scored_us=30000000;intervals=@(,@(-100,900,$true))}
    $s.board=@{eligibility=@{schema='vicity-eligibility/2';confidence='row';segments=@($span)};figures=@{rows_left_out=0}}
    $s.segments=@(@{name='city';start='2026-01-01T12:00:00Z';end='2026-01-01T12:00:30Z';world_step='confirmed'})
    $ready="2026-01-01T11:59:59.950Z  INFO gate.ps1: route ready: city run=$nonce camera=unknown"
    Reject { Assert-Window $s city @($ready) $trace $entry } 'exposure'
    $lines=@($ready.Replace('59.950','57.000'))
    $lines+=@('2026-01-01T12:00:00Z  INFO gate.ps1: segment city starts','2026-01-01T12:00:30Z  INFO gate.ps1: segment city ends')
    foreach ($time in '11:59:30','12:00:01','12:00:30') {
        Reject { Assert-Window $s city ($lines+"2026-01-01T${time}Z Present did not plainly succeed") $trace $entry } 'say-once'
    }
    $GateRoot=$tmp
    Check ((Get-Arm $plan $row $dir $batch $entry).why -match 'found 0') 'missing label'
    foreach ($time in '123456','123457') { New-Item -ItemType Directory "$tmp\20260101-$time-$($row.label)" | Out-Null }
    Check ((Get-Arm $plan $row $dir $batch $entry).why -match 'found 2') 'duplicate label'
    # A batch runner may add its own prefix to gate labels.
    $LabelPrefix='bench-'
    $row=$plan.rows[3]; $label=$row.label
    $dir="$tmp\20260101-120000-$LabelPrefix$label"
    $Lab=$tmp
    New-Item -ItemType Directory -Path $dir,"$tmp\logs" | Out-Null
    $s.person_input=$null
    $s.start=$s.segments[0].start
    $s.identity=@{label="$LabelPrefix$label";scenario='s93-v1-city';build=@{vicity_sha256=$plan.builds.A;input="scenario:$($row.scenario)"
        lane_sha256=$plan.lane_sha256;replacement_sha256=$plan.replacement_sha256
        save=$cfg.save;title_sha256='1'*64;launcher_sha256='2'*64}}
    $s.adapter=@{name='AMD Radeon RX 9070 XT'}
    $s.settings=@{'gate.pictures'='off';'gate.audited_scene'='2560x1440 to 2560x1440';VICITY_CACHE_DIR=$cfg.cache;'gate.max_background_cpu_percent'='12'}
    $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
    @("gate: $dir",'exit 0') | Set-Content "$tmp\logs\$label.log"
    [IO.File]::WriteAllText("$tmp\logs\$label.err",'')
    $batch=@('t batch start job','t game lock held',"t starting $($row.line)","t done $label exit=0 PASS fps=1 dir=$(Split-Path -Leaf $dir)",'t game lock released','t batch end')
    $batch | Set-Content "$tmp\logs\job.batch.log"
    foreach ($f in 'gate-lines.txt','s93-source.log','background-cpu.json','input-live.txt','perf.csv','suite.luau') { Set-Content "$dir\$f" 'stub' }
    $values=@('game: texture_detail = full','game: lod_scale = 1.5','game: grass_lod = 1.5','game: small_cull_threshold = 0',
        'game: rt_dynamic_shadows = on','game: global_illumination_quality = high','VICITY_MNK=0','VICITY_RENDER_AUDIT=1')
    foreach ($key in 'texture_streaming_quality','directional_shadow_quality','reflection_quality','volumetrics_quality','particle_quality','hair_gpu_memory_budget','rt_directional_shadows') {
        $values+="game: $key = ultra"
    }
    $actualFolder="$tmp\A\shader-replace"
    $values+="VICITY_SHADER_REPLACE=$actualFolder"
    Reject { Assert-SuiteQuality $values "$tmp\B\shader-replace" } 'effective VICITY_SHADER_REPLACE'
    Reject { Assert-SuiteQuality ($values -replace 'ultra','low') $actualFolder } 'Ultra'
    $values | Set-Content "$dir\settings.txt"
    $trace | Set-Content "$dir\s93.log"
    $log=$lines+@("t  INFO gate.ps1: suite hashes $($plan.hashes)",
        't  INFO gate.ps1: measurement ends at 40 s: the scenario is done','pad parsed=7 consumption=unknown',
        'wait for every pipeline being made on=true','RT audit active: host top level built',
        '2026-01-01T12:00:00.500Z  INFO RT audit: submitted streamed triangles frame=1 triangles=20')
    Check ((Assert-Window $s city $log $trace $entry) -eq 20) 'no Present warning'
    foreach ($ms in 29999,30500) {
        $span.duration_ms=$ms
        Reject { Assert-Window $s city $log $trace $entry } 'duration'
    }
    $span.duration_ms=30499
    $s.segments[0].end='2026-01-01T12:00:30.499Z'
    $longTrace=$trace -replace '12:00:30.0000000Z','12:00:30.4990000Z' -replace '12:00:30.1000000Z','12:00:30.5990000Z'
    $longTrace=$longTrace -replace '12:00:29.9000000Z','12:00:30.0000000Z'
    Check ((Assert-Window $s city ($log -replace '2026-01-01T12:00:30Z',$s.segments[0].end) $longTrace $entry) -eq 20) '30499 ms accepted'
    $span.duration_ms=30000
    $s.segments[0].end='2026-01-01T12:00:30Z'
    $log+='2026-01-01T12:00:30.001Z Present did not plainly succeed'
    $log | Set-Content "$dir\vicity.log"
    $arm=Get-Arm $plan $row "$tmp\archive" $batch $entry
    Check ($arm.stream -eq 20 -and !$arm.why.Count) "batch archive $($arm.why)"
    foreach ($key in 'lane_sha256','replacement_sha256') {
        foreach ($value in $null,('e'*64)) {
            $s.identity.build[$key]=$value
            $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
            $wrong=Get-Arm $plan $row "$tmp\$key-$([bool]$value)" $batch $entry
            Check (!$wrong.summary -and $wrong.why -match $key) "reject missing or changed $key before compare"
        }
        $s.identity.build[$key]=$plan.$key
    }
    $s | ConvertTo-Json -Depth 10 | Set-Content "$dir\summary.json"
    $log+='2026-01-01T11:58:00Z Present did not plainly succeed'
    $log | Set-Content "$dir\vicity.log"
    $badArm=Get-Arm $plan $row "$tmp\bad-present" $batch $entry
    Check ($badArm.why -match 'say-once') 'boot Present rejection propagated'
    $clock=[Diagnostics.Stopwatch]::StartNew()
    $logPath="$tmp\vise.log"
    # Isolate a cut final field with otherwise valid synthetic bytes.
    $raw="[INFO] S93 run=$nonce seq=165 tick_ms=1 event=$sample"
    [IO.File]::WriteAllText($logPath,$raw.Substring(0,$raw.Length-1)+"`n")
    $cut=@{Source=Get-SuiteCursor $logPath 0;Nonce=$nonce;Seq=164;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    Reject { Read-SuiteTrace $cut } '^truncated trace$'
    Check (!$cut.Last -and $cut.Seq -eq 164) 'cut scout line rejected before advancing'
    $reader=@{Log=$logPath;Offset=0L;Buffer='';Nonce=$nonce;Seq=0;Tick=0;Trace=New-Object Collections.Generic.List[string]}
    [IO.File]::WriteAllText($logPath,"S93 run=$nonce seq=1 tick_ms=1 event=sam")
    $reader.Source=Get-SuiteCursor $logPath 0
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 0) 'partial line buffered'
    [IO.File]::AppendAllText($logPath,"$($sample.Substring(3))`n")
    Read-SuiteTrace $reader
    Check ($reader.Seq -eq 1) 'complete line'
    [IO.File]::AppendAllText($logPath,"[WARN] vicity_gate.luau: vise.log dropped 8 lines: a script may log 16 lines per tick`nS93 run=$nonce seq=10 tick_ms=2 event=$sample`n")
    Reject { Read-SuiteTrace $reader } '^script log budget exceeded by host: 8 lines$'
    [IO.File]::WriteAllText($logPath,'')
    Reject { Read-SuiteTrace $reader } 'rotated'
    # Reproduce batch fields and runner defaults without launching anything.
    $Install="$tmp\bench"
    $savePreset="$Install\saves\presets\progress-70"
    $Foreground=$true; $MaxBackgroundCpuPercent=12; $PlayLines=2; $PlayDraws=1000
    $iniSet=@{D_lod_scale='0.5'}; $over=@{}
    $csv=Select-String '^x,y,z,heading,time,weather,label,settle$' "$Here\README.md" -Context 0,9
    @($csv.Line)+$csv.Context.PostContext | Set-Content "$tmp\r9.csv" -Encoding ascii
    Reject { New-SuiteSurvey "$tmp\r9.csv" "$tmp\survey01" $tmp -CameraProbe -ProvenOnly } 'incompatible'
    New-SuiteSurvey "$tmp\r9.csv" "$tmp\survey01" $tmp -CameraProbe
    $docs=@(Get-Content -LiteralPath "$Here\README.md" | Where-Object { $_ -match '^(survey01-example|full01-warm-first-1-A-house)\|' } |
        ForEach-Object { $_.Replace('<LAB>',$tmp).Replace('<ROUTES>',$tmp) })
    Check ($docs.Count -eq 2 -and $docs[1] -ceq $plan.rows[0].line.Replace('job-warm-','full01-warm-')) 'README Plan row matches generated row'
    foreach ($line in ($docs+$plan.rows.line)) {
        $fields=$line.Split('|')
        $Exe=$fields[1]
        Check ($fields[2] -ceq 'native1440' -and $fields[3] -ceq 'off' -and (Test-Path -LiteralPath $Exe)) 'batch row mode and engine'
        $Set=@{CacheDir=$fields[7];Profile='Ultra';Resolution='1440p'}
        $More=@{VICITY_RENDER_AUDIT='1';VICITY_SUBRENDER_WORKERS='5';VICITY_ANISOTROPY='16';VICITY_THEME_ACCENT='#FF802B'
            VICITY_THEME_BG='#101013';VICITY_SHADER_REPLACE=$fields[5]}
        foreach ($kv in $fields[4].Split(',')) {
            $k,$v=$kv -split '=',2
            $More[$k]=$v.Replace(';',',')
        }
        $sc=Read-Scenario $fields[6]
        $route=Get-SuiteRoute $m $tmp $fields[6] $sc $policy
        Check ($route.Survey -eq ($fields[0] -eq 'survey01-example') -and $route.Survey -eq ($fields[8] -eq 'shot')) 'survey and timed row'
        if ($route.Survey) {
            Check (($route.Points.Name -join ',') -ceq 'yard,wet,yard2,wet-short,metro-negative,wet-long,mixer,water-surface,interior-spawn') 'r9 probe order'
            Check (($route.Points.Settle -join ',') -ceq '30,30,30,20,30,40,10,10,10') 'age experiment'
            foreach ($point in $route.Points) {
                $enabled=($point.Name -like 'yard*').ToString().ToLowerInvariant()
                $delay=if ($point.Name -eq 'wet-long') { 10 } else { 0 }
                Check ((Get-SuiteLua $route $point).Contains("local CAMERA_PROBE, CAMERA_DELAY = $enabled, $delay")) "yard leads and shifted rain $($point.Name)"
            }
            if ($Luau) {
                Test-LuauRoute (Get-SuiteRoute $m $tmp $fields[6] $sc $policy) $route.Points[0]
                Test-LuauRoute (Get-SuiteRoute $m $tmp $fields[6] $sc $policy) $route.Points[5]
                foreach ($variant in 'r8','activated','scripted','eased','params') {
                    Test-LuauRoute $route $route.Points[0] '' abort $variant
                    Test-LuauRoute $route $route.Points[0] RENDER_SCRIPT_CAMS false $variant
                    Test-LuauRoute $route $route.Points[0] DESTROY_CAM unresolved $variant
                }
            }
        }
        Assert-SuiteOptions $policy
    }
    Check ($over.D_lod_scale -eq 'Profile') 'clear detail override'
    $Set.Profile='Low'
    Reject { Assert-SuiteOptions $policy } 'setting conflict'
    $Set.Profile='Ultra'
    Reject { $Install="$tmp\wrong"; Assert-SuiteOptions $policy } 'install differs'
    Reject { $savePreset="$tmp\progress-70"; Assert-SuiteOptions $policy } 'preset differs'
    Reject { $More=$More.Clone(); $More.Remove('VICITY_ALIAS_SHARE'); Assert-SuiteOptions $policy } 'missing.*VICITY_ALIAS_SHARE'
    Reject { $More=$More.Clone(); $More.VICITY_EXTRA='0'; Assert-SuiteOptions $policy } 'extra.*VICITY_EXTRA'
    Reject { $More=$More.Clone(); $More.VICITY_THEME_BG='#10101a'; Assert-SuiteOptions $policy } 'value differs.*VICITY_THEME_BG'
    Reject { $More=$More.Clone(); $More.Remove('VICITY_SHADER_REPLACE'); Assert-SuiteOptions $policy } 'missing.*VICITY_SHADER_REPLACE'
    Reject { $More=$More.Clone(); $More.VICITY_SHADER_REPLACE='other'; Assert-SuiteOptions $policy } 'beside the exe'
    Reject { $More=$More.Clone(); $More.VICITY_SHADER_REPLACE+='\'; Assert-SuiteOptions $policy } 'beside the exe'
    Reject { $Exe="$tmp\missing.exe"; $More=$More.Clone(); $More.VICITY_SHADER_REPLACE="$tmp\shader-replace"; Assert-SuiteOptions $policy } 'missing replacement folder'
    [IO.File]::WriteAllText("$($More.VICITY_SHADER_REPLACE)\vignette\a",'changed')
    Reject { Assert-SuiteOptions $policy } 'replacement digest differs'
    [IO.File]::WriteAllText("$($More.VICITY_SHADER_REPLACE)\vignette\a",'')
    # A lane using just the runner defaults, a different preset and no row extras.
    $minimal=ConvertFrom-Json -InputObject $example
    $minimal.preset='test-save'
    foreach ($key in 'VICITY_SHADER_OPT','VICITY_ALIAS_SHARE') {
        $minimal.more.psobject.Properties.Remove($key)
        $More.Remove($key)
    }
    [IO.File]::WriteAllText("$tmp\minimal.json",($minimal | ConvertTo-Json))
    $five=Read-SuiteLane "$tmp\minimal.json"
    $sc=Read-Scenario "$tmp\probe.scenario"
    $sc.Save='test-save'
    $savePreset="$Install\saves\presets\test-save.zip"
    $probeRoute=Get-SuiteRoute $m $tmp "$tmp\probe.scenario" $sc $five
    Assert-SuiteOptions $five
    Check ($probeRoute.Probe -and $five.More.Count -eq 5) 'five runner defaults and lane-specific preset'
    Add-Type -AssemblyName System.Drawing
    $shotsDir="$tmp\pictures"
    New-Item -ItemType Directory "$shotsDir\frames" | Out-Null
    $burst=@{Pictures=@();PictureUtc=[DateTimeOffset]::UtcNow.AddSeconds(-1).ToString('o');EndUtc=[DateTimeOffset]::UtcNow.AddSeconds(5).ToString('o')}
    $burst.Pictures=@($burst.PictureUtc)*4
    $blank=New-Object Drawing.Bitmap 128,72
    try {
        $blank.Save("$shotsDir\frames\frame-100.png",[Drawing.Imaging.ImageFormat]::Png)
    } finally { $blank.Dispose() }
    Check ((Get-SuitePicture $shotsDir $burst) -like 'possible blank*') 'blank burst'
    $burst.EndUtc=$burst.PictureUtc
    Check ((Get-SuitePicture $shotsDir $burst) -like 'missing*') 'reject burst outside markers'
    $burst.Pictures=@(1..4 | ForEach-Object { $start.AddSeconds(5*$_).ToString('o') })
    $burst.PictureUtc=$burst.Pictures[0]
    $burst.EndUtc=$start.AddSeconds(30).ToString('o')
    function New-TestPicture($number,$seconds) {
        $file="$shotsDir\frames\frame-$number.png"
        $image=New-Object Drawing.Bitmap 128,72
        try {
            foreach ($y in 0..71) { foreach ($x in 0..63) { $image.SetPixel($x,$y,[Drawing.Color]::White) } }
            $image.Save($file,[Drawing.Imaging.ImageFormat]::Png)
        } finally { $image.Dispose() }
        [IO.File]::SetCreationTimeUtc($file,$start.AddSeconds($seconds).UtcDateTime)
    }
    New-TestPicture 32567 5
    New-TestPicture 32768 11.100
    New-TestPicture 32901 15.1
    New-TestPicture 33067 20.1
    Check ((Get-SuitePicture $shotsDir $burst) -like 'missing*') 'automatic alone is not proof'
    New-TestPicture 32736 10.128
    $evidence=@{pictureCandidates=@()}
    Check ((Get-SuitePicture $shotsDir $burst $evidence) -ceq 'review frame-32567.png,frame-32736.png,frame-32901.png,frame-33067.png') 'mixer automatic capture'
    Check ($evidence.pictureCandidates.Count -eq 5 -and $evidence.pictureCandidates[2].automatic) 'retains automatic candidate'
    $copy=$burst.Clone(); $copy.Pictures=@($burst.PictureUtc)*4
    Check ((Get-SuitePicture $shotsDir $copy) -like 'duplicate*') 'no reused request'
    New-TestPicture 32737 10.128
    Check ((Get-SuitePicture $shotsDir $burst) -like 'duplicate*') 'equal timestamp duplicate'
    New-TestPicture 32737 11.99
    Check ((Get-SuitePicture $shotsDir $burst) -like 'duplicate*') 'later unexplained duplicate'
    New-TestPicture 32737 12
    Check ((Get-SuitePicture $shotsDir $burst) -like 'review *') 'upper bound exclusive'
    $copy=$burst.Clone(); $copy.EndUtc=$start.AddSeconds(20.1).ToString('o')
    Check ((Get-SuitePicture $shotsDir $copy) -like 'missing*') 'no frame on end marker'
    $v2="$Here\scenarios\suite-v2"
    $def=Get-Content "$v2\routes.json" -Raw | ConvertFrom-Json
    $path="$v2\full7.scenario"
    $full=Read-Scenario $path
    $fullRun=Get-SuiteRoute $def $v2 $path $full $policy
    Check ($fullRun.Full7 -and $fullRun.Survey -and !$fullRun.Dry -and $fullRun.Points.Count -eq 7) 'one Full7 launch'
    Check (($fullRun.Points.Settle -join ',') -ceq '30,20,30,10,10,10,10') 'r9 rain windows'
    (Get-Content $path) -replace '^name .*','name s93-v2-full7-dry' | Set-Content "$tmp\dry.scenario" -Encoding ascii
    Check (Get-SuiteRoute $def $v2 "$tmp\dry.scenario" (Read-Scenario "$tmp\dry.scenario") $policy).Dry 'unscored rehearsal'
    Reject { Get-SuiteRoute $def $v2 $path $full $policy -ProvenOnly } 'ProvenOnly'
    $full.Sha='changed'
    Reject { Get-SuiteRoute $def $v2 $path $full $policy } 'digest'
    $full.Sha=$def.scenario_sha256
    $def.render_policy='upscaled'
    Reject { Get-SuiteRoute $def $v2 $path $full $policy } 'definition'
    $def.render_policy='native'
    Check (!(Test-SuiteRain @{rain='1'} OTHER)) 'unproven weather'
    Check ((Get-SuitePose @{camera=@{roll='-0.00'}}) -ceq (Get-SuitePose @{camera=@{roll='0.00'}})) 'signed zero roll'
    # Exercise the actual polling loop separately from the Lua/card test.
    # The mock writes receipts but no PNGs, so none may be scored.
    Check ((Test-Full7Duration 29999.074) -and (Test-Full7Duration 29998)) 'millisecond edge tolerance'
    Check (!(Test-Full7Duration 29997.999) -and !(Test-Full7Duration 29900) -and !(Test-Full7Duration 30500)) 'short or late window'
    $delayed=@{Stage=4;Last=2;Ready=1;Full7=$def}
    Check ((Get-SuitePhase $delayed guard 5 10) -eq 'settle' -and $delayed.Stale -and $delayed.LateStart) 'Full7 records guard faults locally'
    Check ((Get-SuitePhase $delayed segment 6 10) -eq 'segment') 'continue to release on stale samples'
    $delayed.Trace=New-Object Collections.Generic.List[string]
    $delayed.StartUtc='started'; $delayed.Nonce='test'; $delayed.Seq=0
    Receive-SuiteEvent $delayed 'S93 run=test seq=1 tick_ms=1 event=release' 7
    Check ($delayed.EarlyRelease -and $delayed.Stage -eq 5) 'retain early release after a Full7 start'
    # Startup zeros and short positive flickers cannot satisfy the wait.
    $rainState=@{Full7=$def}
    $rainOrigin=[DateTimeOffset]::Parse('2026-01-01T00:00:00Z')
    function Send-Rain($age,$level) {
        Update-Full7Rain $rainState @{rain=$level;age=$age} $rainOrigin.AddMilliseconds($age).ToString('o')
    }
    Send-Rain 0 0
    foreach ($ms in 1..110) { Send-Rain ($ms*100) 0.4 }
    Check (!$rainState.RainRecovered) 'initial rise is not recovery'
    Send-Rain 11100 0
    foreach ($ms in 112..128) { Send-Rain ($ms*100) 0.25 }
    Send-Rain 12900 0
    foreach ($ms in 130..220) { Send-Rain ($ms*100) 0.26 }
    Send-Rain 22100 '?'
    Send-Rain 22200 0.3
    Send-Rain 23000 0.3
    foreach ($ms in 231..329) { Send-Rain ($ms*100) 0.3 }
    Check (!$rainState.RainRecovered -and $rainState.Rain.positive_ms -eq 9900) 'unknown and missing readings reset continuity'
    Send-Rain 33000 0.3
    Check ($rainState.RainRecovered -and $rainState.Rain.transitions.Count -eq 5) 'ten seconds and all edges'
    $rainState.RainReady=$true
    Send-Rain 33100 0
    Start-Full7RainWindow $rainState metro
    Check $rainState.RainFailed 'drop in guard prevents scoring'
    Check (($def.scenes.id -join ',') -ceq 'yard,wet-street,metro,mixer,underwater,interior,low-flyover' -and
        ($fullRun.Points.Weather -join ',') -ceq 'CLEAR,RAIN,RAIN,CLEAR,CLEAR,CLEAR,CLEAR') 'unchanged order and weather'
    # Rehearsal sign changes, with regular samples between edges. The second
    # nonce starts 59.949 s later. Do not join positive runs across reloads.
    $rainState=@{Full7=$def}
    Send-Rain 30 0
    foreach ($n in 0..427) { Send-Rain (192+100*$n) 0.45 }
    Send-Rain 43085 0
    Send-Rain 58993 0
    $rainState.Remove('Rain')
    $rainOrigin=$rainOrigin.AddMilliseconds(59949)
    Send-Rain 92 0.27
    Send-Rain 182 0
    Send-Rain 26288 0
    foreach ($n in 0..99) { Send-Rain (26384+100*$n) 0.26 }
    Check (!$rainState.RainRecovered) 'rehearsal still waiting after 9.9 s'
    Send-Rain 36384 0.36
    Check ($rainState.RainRecovered -and $rainState.Rain.positive_ms -eq 10000 -and
        $rainState.Rain.offset+$rainState.Rain.age -eq 96333 -and
        $rainState.Rain.transitions[-1].since_first_ms -eq 86333) 'rehearsal rain qualifies at 96.333 s'
    $loop=Invoke-TestLoop full7
    Check ($loop.why -eq 'the scenario is done' -and $loop.ran.Count -eq 7 -and
        $loop.suite.Visits.Count -eq 6 -and !$loop.rejections.Count) "seven windows in one launch $($loop.why)"
    $warm=@($loop.notes -like 'unscored rain warm-up *')
    Check ($loop.suite.Primed -and $warm.Count -eq 2 -and $warm[1] -like '* released *' -and
        $loop.notes.IndexOf($warm[1]) -lt $loop.notes.IndexOf('segment wet-street starts') -and
        $warm[1] -notlike "*$($loop.suite.Visits[1].Nonce)*" -and
        (Test-Path "$tmp\full7\suite-rain-warmup.luau")) 'separate released rain visit before wet markers'
    $veto=$loop.notes.IndexOf('unscored wet-street failed weather during rain settle')
    Check ($loop.suite.Visits[1].RainFailed -and $veto -ge 0 -and
        $veto -lt $loop.notes.IndexOf('segment wet-street starts') -and
        !$loop.suite.Visits[3].RainFailed) 'unsettled rain veto before markers, continue to clear scenes'
    Check ($loop.fake.pictureTimes.Count -eq 14 -and !@(0..13 | Where-Object {
        [Math]::Abs($loop.fake.pictureTimes[$_]-(10.5+10*($_%2))) -gt 0.001
    }).Count) "two captures per visit $($loop.fake.pictureTimes)"
    Check ($loop.notes[-1] -eq "build full7_failed=$($def.scenes.id -join ',')") 'mock missing property evidence'
    if ($Luau) {
        for ($i=0;$i -lt 7;$i++) {
            if ($i -eq 1) {
                $wetPoint=$fullRun.Points[1]
                $stamp=$start.AddSeconds(80)
                $timeoutRun=Get-SuiteRoute $def $v2 $path $full $policy
                $timeoutRun.Priming=$true
                Test-LuauRoute $timeoutRun $wetPoint
                Complete-SuitePoint $timeoutRun
                Check (!$timeoutRun.WarmRain.ready -and $timeoutRun.WarmRain.end_ms -ge 120000) 'no gap times out and releases'
                $fullRun.Priming=$true
                Test-LuauRoute $fullRun $wetPoint '' gap
                Complete-SuitePoint $fullRun
                Check ($fullRun.WarmRain.ready -and $fullRun.WarmRain.end_ms -ge 96399 -and
                    $fullRun.WarmRain.end_ms -lt 96700) 'wait through dry gap and flicker before release'
                $timeoutRun=$fullRun.Clone()
                $timeoutRun.Trace=New-Object Collections.Generic.List[string]
                Test-LuauRoute $timeoutRun $wetPoint '' dry
                Check ($timeoutRun.RainFailed -and $timeoutRun.Stage -eq 5 -and $timeoutRun.Tick -ge 96000) 'dry settle reaches limit and releases'
            }
            $stamp=$start.AddSeconds(100*($i+1))
            $fullRun.StartUtc=$stamp.UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ',$Inv)
            $fullRun.EndUtc=$stamp.AddSeconds(30).UtcDateTime.ToString('yyyy-MM-ddTHH:mm:ss.ffffffZ',$Inv)
            $fullRun.Pictures=@()
            foreach ($target in 10,20) {
                New-TestPicture (3001+100*$i+$target) (100*($i+1)+$target+0.1)
                $fullRun.Pictures+=$stamp.AddSeconds($target).UtcDateTime.ToString('o')
            }
            $fullRun.PictureUtc=$fullRun.Pictures[0]
            $seg=$fullRun.Points[$i]
            $lua=Get-SuiteLua $fullRun $seg
            Check ($lua.Contains('local CAMERA_PROBE, CAMERA_DELAY = false, 0') -and !$lua.Contains('@FULL7_CAMERA@')) 'fixed camera'
            if ($i -eq 1) {
                Test-LuauRoute $fullRun $seg '' lateRain
                Check ($fullRun.PositiveBefore -ge 12900 -and $fullRun.Tick -gt 72000) 'fresh positive run delays wet readiness'
            } else { Test-LuauRoute $fullRun $seg }
            if ($i -lt 6) { Complete-SuitePoint $fullRun }
        }
        Save-SuiteCards $fullRun $shotsDir
        $pins=@{suite_sha256=$fullRun.Definition}
        foreach ($point in $fullRun.Points) {
            $card=Get-Content "$shotsDir\s93-$($point.Name).json" -Raw | ConvertFrom-Json
            Check (!$card.issues.Count -and $card.frames.Count -eq 2 -and $card.pins.Count -eq 4) "Full7 $($point.Name) $($card.issues)"
            if ($point.Weather -eq 'RAIN') {
                Check ($card.rainTrace.settled -and $card.rainTrace.positive_before_ms -ge 10000 -and
                    $card.rainTrace.start_ms -gt 96000 -and
                    $card.rainTrace.end_ms-$card.rainTrace.start_ms -eq 30000) 'record process ages and positive lead'
            }
            if ($point.Name -eq 'wet-street') {
                Check ($card.rainTrace.warmup.transitions.Count -eq 5 -and $card.rainTrace.transitions.Count -eq 2) 'preserve all warm and scored transitions'
            }
            $pins["card_$($point.Name)"]=Get-Sha256 "$shotsDir\s93-$($point.Name).json"
        }
        @{identity=@{scenario='s93-v2-full7-dry';build=$pins}} | ConvertTo-Json -Depth 4 | Set-Content "$shotsDir\summary.json"
        & "$Here\full7.ps1" -Run $shotsDir -Out "$tmp\sheet" | Out-Null
        $rows=@(Import-Csv "$tmp\sheet\scenes.csv")
        Check ($rows.Count -eq 7 -and !($rows.status -ne 'dry') -and (Get-Item "$tmp\sheet\full7.png").Length) 'dry sheet and unscored table'
        $wet=$fullRun.Visits[1]
        $wet.RainFailed=$timeoutRun.RainFailed
        Save-SuiteCards $fullRun $shotsDir
        $failed=Get-Content "$shotsDir\s93-wet-street.json" -Raw | ConvertFrom-Json
        Check (($failed.issues -join ',') -eq 'weather' -and $notes[-1] -eq 'build full7_failed=wet-street') 'timeout withholds only that scene'
        $wet.RainFailed=$false
        for ($i=0;$i -lt $fullRun.Trace.Count;$i++) {
            if ($fullRun.Trace[$i] -like "*run=$($wet.Nonce) *event=view *rain=0.5 *" -and
                [DateTimeOffset]::Parse($fullRun.Trace[$i].Split(' ')[0]) -gt $start.AddSeconds(215)) {
                $fullRun.Trace[$i]=$fullRun.Trace[$i].Replace('rain=0.5 ','rain=0 ')
                break
            }
        }
        Save-SuiteCards $fullRun $shotsDir
        $cut=Get-Content "$shotsDir\s93-wet-street.json" -Raw | ConvertFrom-Json
        Check ($cut.rainCut -and $cut.status -eq 'failed' -and $notes[-1] -eq 'build full7_failed=wet-street') 'mid-window cut excludes only wet street'
    }
    # Real PS 5.1 parameter binding, launched without -Reporter.
    $stage="$tmp\export"
    New-Item -ItemType Directory "$stage\gate\scenarios\suite-v2" | Out-Null
    Copy-Item "$v2\routes.json" "$stage\gate\scenarios\suite-v2"
    Copy-Item "$Here\full7.ps1" "$stage\gate"
    Add-Type -OutputAssembly "$stage\vicity-gate.exe" -OutputType ConsoleApplication -TypeDefinition @"
public class Full7Stub {
    public static int Main(string[] args) {
        System.IO.File.Copy(System.IO.Path.Combine(args[3],"stub.json"),args[5]);
        return 2;
    }
}
"@
    $fixtureDir="$stage\run"
    New-Item -ItemType Directory "$fixtureDir\frames" | Out-Null
    Copy-Item "$shotsDir\frames\frame-32567.png" "$fixtureDir\frames"
    $pins=@{suite_sha256=Get-Sha256 "$v2\routes.json"}
    $stubRows=foreach ($fixtureScene in $def.scenes) {
        $fixtureId=$fixtureScene.id
        $file="$fixtureDir\s93-$fixtureId.json"
        $frame=@{name='frame-32567.png';sha256=Get-Sha256 "$fixtureDir\frames\frame-32567.png"}
        @{label=$fixtureId;frames=@($frame)} | ConvertTo-Json -Depth 4 | Set-Content $file
        $pins["card_$fixtureId"]=Get-Sha256 $file
        @{id=$fixtureId;status='diagnostic only';A=@{average_fps=50.434001;mean_ms=19.8289;p99_ms=22.12;max_ms=25;max_ms_excluding_picture_frames=23.45}}
    }
    @{schema='vicity-diagnostic-result/2';validated=$false;definition_sha256=$pins.suite_sha256;scenes=$stubRows} |
        ConvertTo-Json -Depth 6 | Set-Content "$fixtureDir\stub.json"
    @{verdict='PASS';identity=@{scenario='s93-v2-full7';build=$pins}} | ConvertTo-Json -Depth 4 | Set-Content "$fixtureDir\summary.json"
    $thread=[Threading.Thread]::CurrentThread
    $oldCulture=$thread.CurrentCulture
    try {
        $thread.CurrentCulture=[cultureinfo]'de-DE'
        & "$stage\gate\full7.ps1" -Run $fixtureDir -Out "$tmp\timed" | Out-Null
        $row=@(Import-Csv "$tmp\timed\scenes.csv")[0]
        Check ($row.fps -ceq '50.434' -and $row.mean_ms -ceq '19.829' -and $row.p99_ms -ceq '22.120' -and
            $row.max_ms -ceq '25.000' -and $row.max_ms_excluding_picture_frames -ceq '23.450') "default reporter and invariant CSV $($row | ConvertTo-Json -Compress)"
    } finally { $thread.CurrentCulture=$oldCulture }
    foreach ($fixtureRow in $stubRows) { $fixtureRow.status='single-launch diagnostic' }
    @{schema='vicity-diagnostic-result/2';validated=$false;definition_sha256=$pins.suite_sha256;single_launch_only=$true;scenes=$stubRows} |
        ConvertTo-Json -Depth 6 | Set-Content "$fixtureDir\stub.json"
    & "$stage\gate\full7.ps1" -Run $fixtureDir -Out "$tmp\single" | Out-Null
    $rows=@(Import-Csv "$tmp\single\scenes.csv")
    Check ($rows.Count -eq 7 -and !($rows.status -cne 'single-launch diagnostic') -and $rows[0].fps -ceq '50.434') 'single-launch label with figures'
    # Even a stale reporter returning figures cannot populate a rejected export.
    @{verdict='FAIL';identity=@{scenario='s93-v2-full7';build=$pins}} | ConvertTo-Json -Depth 4 | Set-Content "$fixtureDir\summary.json"
    & "$stage\gate\full7.ps1" -Run $fixtureDir -Out "$tmp\rejected" | Out-Null
    Check ($LASTEXITCODE -eq 2) 'rejected export exit'
    $rows=@(Import-Csv "$tmp\rejected\scenes.csv")
    Check ($rows.Count -eq 7 -and !($rows.status -cne 'FAILED') -and !($rows.reason -notlike '*rejected launch, not scored*') -and
        !($rows.fps -ne '') -and !($rows.max_ms -ne '')) 'rejected launch has no exported figures'
    $probeLoop=Invoke-TestLoop probe
    Check ($probeLoop.suite.Stage -eq 5 -and $probeLoop.suite.Placed -eq 2 -and $probeLoop.suite.PictureUtc -and
        $probeLoop.fake.pictureTimes.Count -eq 4 -and !@(0..3 | Where-Object { $probeLoop.fake.pictureTimes[$_] -ne 5.5+5*$_ }).Count) "full scout with probes, placed and picture $($probeLoop.why) $($probeLoop.suite.Placed) $($probeLoop.fake.pictureTimes) $($probeLoop.rejections)"
    $multi=Invoke-TestLoop survey
    Check ($multi.suite.Stage -eq 5 -and $multi.suite.Visits.Count -eq 1 -and (Test-Path "$tmp\survey\s93-test2.json")) "survey after skipped point $($multi.why)"
    $skipped=Get-Content "$tmp\survey\s93-test1.json" -Raw | ConvertFrom-Json
    Check ($skipped.issues -contains 'unstreamed' -and !$skipped.validated) 'unstreamed visit retained'
    $skippedFrames=@(Read-SuiteFrames @($multi.suite.Trace -like "* run=$($skipped.run) *") $skipped.run -Scout)
    Check ($skippedFrames[0].event -eq 'skip' -and $skipped.classification -eq 'unknown') 'offline skip'
    $ok=Invoke-TestLoop happy
    Check ($ok.why -eq 'the scenario is done' -and !$ok.rejections.Count -and $ok.suite.Stage -eq 5) "complete flight with watched script locked against reload ($($ok.why))"
    $order=@($ok.notes -match '^route ready:|^segment ' )
    Check ($order.Count -eq 3 -and $order[0] -like 'route ready:*' -and $order[1] -like '* starts' -and $order[2] -like '* ends' -and
        $ok.suite.Trace[-1] -match 'event=release' -and $ok.suite.Tick/1000 -gt $ok.suite.Ended) 'ready, start, end, release'
    $window=$ok.ran[0]
    Check ($window.From -eq $ok.suite.Ready+3.125 -and $window.To-$window.From -eq 30) 'fresh marker after guard and full duration'
    Check ($ok.fake.cpu -eq $window.From -and $ok.cpu[0].From -eq 0 -and $ok.cpu.Count -eq 30 -and $ok.cpu[-1].From -eq 29) 'CPU starts at marker and covers segment'
    Check (@($ok.suite.Pad -eq 'press A').Count -eq 3) 'play detection wins over fourth press'
    $cap=Invoke-TestLoop cap
    Check (@($cap.suite.Pad -eq 'press A').Count -eq 2) 'boot cap'
    $quit=Invoke-TestLoop 'exit'
    Check ($quit.ended -and $quit.phase -eq 'prepare' -and !$quit.ran.Count -and $quit.notes[-1] -like 'ended by itself*') 'exit while preparing'
    Check ($quit.rejections -like 'suite incomplete*') 'exit recorded as rejection'
    $quit=Invoke-TestLoop quitTimed
    Check ($quit.ended -and $quit.phase -eq 'segment' -and !$quit.ran.Count -and $quit.rejections -like 'suite incomplete*') 'exit mid-segment'
    $miss=Invoke-TestLoop missed
    Check ($miss.rejections -contains 'missed timed pad step' -and $miss.step -eq 1) 'unwritten timed step at end'
    foreach ($phase in 'prepare','guard','segment','drain') {
        $stop=Invoke-TestLoop "device-$phase"
        Check ($stop.phase -eq $phase -and $stop.why -eq 'device-loss stop' -and $stop.rejections -like 'suite incomplete*') "device stop in $phase"
    }
    foreach ($case in 'memory','stall') {
        $stop=Invoke-TestLoop $case
        Check ($stop.phase -eq 'segment' -and $stop.why -eq "$case stop" -and $stop.rejections -like 'suite incomplete*') "$case stop during segment"
    }
    $gone=Invoke-TestLoop disappear
    Check (!$gone.suite.Source -and $gone.why -match 'vise.log' -and $gone.rejections.Count) 'vanished log before pin'
    $vanished=Invoke-TestLoop vanished
    Check ($vanished.rejections -like 'VISE source archive failed:*') 'lost pinned log recorded after loop'
    $failures=@{truncated='truncated trace';lateStart='late start';noEvidence='missing load evidence';timeout='release timeout';early='early release';missing='missing VISE';failure='failure actor lost'
        nonce='readiness timeout';late='readiness timeout';duplicate='trace loss or duplicate';stale='stale trace'
        collision='collision/load timeout';rotate='VISE log rotated'}
    foreach ($case in $failures.Keys) {
        $failed=Invoke-TestLoop $case
        Check ($failed.why -match $failures[$case] -and $failed.why -in $failed.rejections -and
            ($case -eq 'timeout' -or !$failed.suite.Start)) "$case rejected ($($failed.why))"
    }
    $failed=Invoke-TestLoop append
    Check ($failed.why -match 'pad write .*failed' -and $failed.fake.retries -eq 4 -and $failed.step -eq 0 -and
        $failed.suite.Pad[-1] -eq 'press Y 100') "failed timed append ($($failed.why))"
    $retry=Invoke-TestLoop retry
    Check ($retry.why -eq 'the scenario is done' -and $retry.fake.retries -eq 1 -and @($retry.suite.Pad -eq 'trigger r 0.55').Count -eq 1) 'transient append retried once'
    $partial=Invoke-TestLoop partial
    Check ($partial.why -match 'partial pad write' -and $partial.suite.Pad[-1] -eq 'stick l 0 0' -and $partial.phase -eq 'drain') 'partial neutral reset rejected'
    function Get-Arm($plan,$row,$dest) {
        if ($row.id -eq 'city' -and $row.side -eq 'B') { return @{why=@('missing drive')} }
        $fig=@{fps=@{average=1};frame_ms=@{p99=2;longest=3};over_50_ms_per_minute=0;over_100_ms_per_minute=0}
        if ($row.id -eq 'house' -and $row.side -eq 'A') { $fig.frame_ms.p99=$null }
        if ($row.id -eq 'water' -and $row.side -eq 'B') { $fig.fps.average='1' }
        if ($row.id -eq 'sunset') { $fig.Remove('over_50_ms_per_minute') }
        $reasons=@()
        if ($row.id -eq 'wet-night' -and $row.side -eq 'A') { $reasons=$badArm.why }
        @{why=$reasons;shared='same';terminal=$true;summary=@{start=$row.label;board=@{figures=$fig}}}
    }
    function Invoke-Pair($a,$b,$output,$repeat) {
        Check ($output -like '*.diagnostic-only') 'label raw compare files'
        @{comparable=$true;refused=$false}
    }
    New-Item -ItemType Directory $Job | Out-Null
    $Lab=$tmp
    Check ((Collect-Matrix $plan) -eq 2) 'incomplete suite'
    $records=@(Get-Content "$Job\results.jsonl" | ForEach-Object { $_ | ConvertFrom-Json })
    Check ($records.Count -eq 7 -and !$records[1].route_observed -and !$records[1].'B-A'.Count -and $records[2].'B-A'.Count -eq 5) 'no pairing across holes'
    Check ([IO.File]::ReadAllBytes("$Job\results.jsonl")[0] -eq 123) 'BOM-free results'
    foreach ($record in $records) {
        Check ($record.status -ceq 'diagnostic only / validated=false / tested 0 of 7' -and $record.validated -eq $false) 'diagnostic row'
    }
    foreach ($i in 0,3,6) {
        Check (!$records[$i].'B-A'.Count -and $records[$i].reasons -match 'non-numeric') 'invalid figures withhold delta'
    }
    Check (!$records[4].route_observed -and !$records[4].'B-A'.Count -and $records[4].reasons -match 'say-once') 'Present blocks comparison'
    "Suite checks passed ($passed)"
} finally {
    if ([IO.Path]::GetDirectoryName($tmp) -eq [IO.Path]::GetTempPath().TrimEnd('\') -and (Split-Path -Leaf $tmp) -match '^[a-f0-9]{32}$') {
        Remove-Item -LiteralPath $tmp -Recurse -Force
    }
}
# The unvalidated reporter exits 2 even on success. Return the test result to CI.
exit 0
