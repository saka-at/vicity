# No install, game, development tools, Pester or writes required.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'checks.ps1')

function Assert-GateTest([bool]$Pass, [string]$What) {
    if (-not $Pass) { throw "gate test failed: $What" }
}

$common = @('VICITY_FRAME_RATE=0', 'game: frame_generation = off')
$native = $common + @('VICITY_UPSCALER=off', 'VICITY_RESOLUTION=1920x1080', 'game: scaling_mode = 1/1')
$fsr = $common + @('VICITY_UPSCALER=fsr', 'VICITY_RESOLUTION=2560x1440', 'VICITY_UPSCALER_SCALE=0.75')
$uhd = $common + @('VICITY_UPSCALER=fsr', 'VICITY_RESOLUTION=3840x2160', 'VICITY_UPSCALER_SCALE=0.6667')
$a = 'INFO vicity_gpu::draw: scene audit: multi-target draw with depth viewport=1920x1080 colour=Some("1920x1080") depth=Some("1920x1080") targets=6 scissor=None output=1920x1080 host_upscaler=false'
$b = $a.Replace('1920x1080', '1920x1088').Replace('output=1920x1088', 'output=2560x1440').Replace('false', 'true')
$c = $b.Replace('output=2560x1440', 'output=3840x2160').Replace('1920x1088', '2560x1440')
$other = $a.Replace('targets=6','targets=3')
Assert-GateTest ((Test-GateRender Native1080 $native @($other, $a)).Scene -eq '1920x1080 to 1920x1080') 'native'
$styled = $a.Replace('draw:', "draw$([char]27)[0m$([char]27)[2m:$([char]27)[0m")
Assert-GateTest ((Test-GateRender Native1080 $native $styled).Scene -eq '1920x1080 to 1920x1080') 'coloured log'
Assert-GateTest ((Test-GateRender Fsr1440 $fsr $b).Scene -eq '1920x1088 to 2560x1440') 'aligned FSR'
Assert-GateTest ((Test-GateRender Fsr1440 $fsr ($b.Replace('1088','1080'))).Scene -eq '1920x1080 to 2560x1440') 'unaligned FSR'
Assert-GateTest ((Test-GateRender Fsr4K $uhd $c).Scene -eq '2560x1440 to 3840x2160') '4K'
Assert-GateTest ([bool](Test-GateRender Native1080 $native @()).Error) 'missing audit'
Assert-GateTest ([bool](Test-GateRender Native1080 $null $a).Error) 'missing settings'
Assert-GateTest ([bool](Test-GateRender Native1080 $native $other).Error) 'wrong target count'
Assert-GateTest ([bool](Test-GateRender Native1080 $native ($a.Replace('depth=Some("1920x1080")','depth=None'))).Error) 'missing depth'
Assert-GateTest ([bool](Test-GateRender Native1080 $native ($a.Replace('viewport=1920x1080','viewport=1280x720'))).Error) 'upscaled viewport'
Assert-GateTest ([bool](Test-GateRender Native1080 $native ($a.Replace('colour=Some("1920x1080")','colour=Some("1280x720")'))).Error) 'upscaled colour buffer'
Assert-GateTest ([bool](Test-GateRender Native1080 $native ($a.Replace('output=1920x1080','output=2560x1440'))).Error) 'output size'
Assert-GateTest ([bool](Test-GateRender Native1080 $native ($a.Replace('false','true'))).Error) 'host upscaling'
Assert-GateTest ([bool](Test-GateRender Native1080 ($native + 'game: frame_generation = on') $a).Error) 'frame generation'
Assert-GateTest ([bool](Test-GateRender Native1080 ($native + 'VICITY_FRAME_RATE=60') $a).Error) 'cap'
Assert-GateTest ([bool](Test-GateRender Fsr1440 $fsr @($b, $b.Replace('1088','1080'))).Error) 'ambiguous render height'
Assert-GateTest ([bool](Test-GateRender Fsr1440 ($fsr + 'VICITY_UPSCALER=dlss') $b).Error) 'wrong upscaler'
Assert-GateTest ([bool](Test-GateRender Fsr1440 ($fsr + 'VICITY_UPSCALER_SCALE=0.5') $b).Error) 'wrong scale'

$qhd = $native -replace '1920x1080','2560x1440'
$q = $a.Replace('1920x1080','2560x1440')
Assert-GateTest ((Test-GateRender Native1440 $qhd $q).Scene -eq '2560x1440 to 2560x1440') 'native 1440'
Assert-GateTest ([bool](Test-GateRender Native1440 $qhd @()).Error) 'missing native'
Assert-GateTest ([bool](Test-GateRender Native1440 $qhd @($q,$a)).Error) 'mixed native'
Assert-GateTest ([bool](Test-GateRender Native1440 $fsr $q).Error) 'FSR'
Assert-GateTest ([bool](Test-GateRender Native1440 $qhd ($q.Replace('false','true'))).Error) 'host scaler'
Assert-GateTest ([bool](Test-GateRender Native1440 ($qhd + 'game: frame_generation = on') $q).Error) 'FG'
Assert-GateTest ([bool](Test-GateRender Native1440 ($qhd + 'game: scaling_mode = 1/2') $q).Error) 'scale'

$before = @(400, 800, 200, 300)
Assert-GateTest ((Measure-GateOutsideCpu $before @(440, 860, 240, 350)) -eq 10) 'CPU outside game'
Assert-GateTest ((Measure-GateOutsideCpu $before @(440, 860, 240, 361)) -eq 0) 'counter skew'
Assert-GateTest ($null -eq (Measure-GateOutsideCpu $before $before)) 'zero interval'
Assert-GateTest ($null -eq (Measure-GateOutsideCpu $before $null)) 'missing counters'
Assert-GateTest ($null -eq (Measure-GateOutsideCpu $before @(440, 860, 240, 299))) 'regressing clock'
function New-GateSample($From, $Percent, $Length = 1.0) {
    [pscustomobject]@{ Segment='route'; From=$From; Percent=$Percent; Seconds=$Length }
}
$high = @((New-GateSample 0 11), (New-GateSample 1 11))
Assert-GateTest (-not (Get-GateCpuProblem $high 10)) 'short spike'
Assert-GateTest (-not (Get-GateCpuProblem ($high + (New-GateSample 2 10) + $high) 10)) 'equal threshold'
Assert-GateTest (-not (Get-GateCpuProblem ($high + $high) 10)) 'segment reset'
Assert-GateTest ([bool](Get-GateCpuProblem ($high + (New-GateSample 2 11)) 10)) 'sustained load'
Assert-GateTest ([bool](Get-GateCpuProblem @((New-GateSample 0 11 1.51), (New-GateSample 1.51 11 1.51)) 10)) 'actual elapsed time'
Assert-GateTest ([bool](Get-GateCpuProblem @() 10)) 'no samples'
Assert-GateTest ([bool](Get-GateCpuProblem @((New-GateSample 0 $null)) 10)) 'failed sample'
$previous=@{1=@{Start=1;Ticks=15};2=@{Start=1;Ticks=20};3=@{Start=1;Ticks=10}}
$current=@{1=@{Start=1;Ticks=25;Name='host'};2=@{Start=2;Ticks=100};3=@{Start=1;Ticks=30;Name='worker'}}
$top=@(Get-GateTopCpu $previous $current 100)
Assert-GateTest ($top.Count -eq 2 -and $top[0].Name -eq 'worker' -and $top[1].Percent -eq 10) 'CPU ranking and PID reuse'
Assert-GateTest (!@(Get-GateTopCpu $null $current 100).Count) 'no invented baseline'
Assert-GateTest (!(Get-GateProcessCpu $PID).ContainsKey($PID)) 'exclude game process'
'Gate checks passed'
