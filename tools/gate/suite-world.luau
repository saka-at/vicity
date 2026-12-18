-- One instance from placement through release. dt is a script clock, not UTC.
local SCOUT, START_YAW = @SCOUT@, @START_YAW@
local ID, KIND, PROBE = "@ID@", "@MODE@", @PROBE@
local TP, DOOR, TIME, WEATHER, ROUTE = @TP@, @DOOR@, @TIME@, @WEATHER@, @ROUTE@
local MODEL, SETTLE, SETUP = "@MODEL@", @SETTLE@, @SETUP@
-- Script seconds between observer reads. Compare to receipt gaps before tuning.
local SURVEY, TASK, CONTROL = @SURVEY@, @TASK@, @CONTROL@
local PROVEN, CONFIRMED = @PROVEN@, @CONFIRMED@
local CAMERA_PROBE, CAMERA_DELAY = @CAMERA_PROBE@, @CAMERA_DELAY@
local FULL7_CAMERA = @FULL7_CAMERA@ -- rendered r9 XYZ, independent of swimming or ground snap
local VIEW = @VIEW@ -- absolute initial yaw, pitch, vertical field in degrees
local SAMPLE_SECONDS = 0.1
local t, seq, nextSample = 0, 0, 0
local maxLoadMs, metroSince, metroPlaced = 0, nil, nil
local phase, since, stable = "init", 0, 0
local ped, target, cam, dest, moving, boardAt
local snap, origin, taskSent, latestView, unsafe
local ground, attempts, unstreamed = nil, 0, false
local applied, taskBlocked = false, false
local relative = (VIEW[1]-START_YAW+180)%360-180
local mobile = KIND == "drive" or KIND == "boat"
local anchor, cameraStarted, cameraMatches, lastFrozen
local attempt, trial, trialAt = "game", 0, 0
local pausedByUs, weatherByUs = false, false
local weatherAt, observed, weatherDrift
local warmRain, rainStableMs, rainLimitMs = @RAIN_WAIT@
local positiveAt, lastRainAt, established, gap, rainReady
local discover = SCOUT and not PROVEN and KIND == "on-foot"
local loading, held = false, false
local U = "unknown"
-- Timestamp and number at capture. Only the tick callback writes to VISE.
-- The initial getter burst drains in FIFO order, even after a failure.
local pending = {}
local function enqueue(line)
    assert(#line <= 256, "trace overflow")
    table.insert(pending,line)
end
local function flush()
    for _ = 1,math.min(8,#pending) do
        vise.log(table.remove(pending,1))
    end
end
local function emit(event, data)
    -- VISE passed 256 payload bytes. Budget nine digits for each counter.
    assert(seq < 999999999 and t < 1000000, "trace counter overflow")
    local line = string.format("S93 run=%s seq=%d tick_ms=%d event=%s %s", ID, seq+1, math.floor(t*1000), event, data or "")
    enqueue(line)
    seq += 1
end
local function call(name, sig, ...)
    return vise.native.call(name, sig, ...)
end
-- Scalar and by-value vector candidates from co-op. Enable timed use only
-- after checking this VISE build. Never pass native output pointers.
local seen = {}
local function modelText(value)
    if type(value) == "string" and #value == 18 and value:match("^0x%x+$") then
        return if PROVEN then value else "0x"..string.upper(string.sub(value,3))
    end
    return U
end
local function probeText(v, units)
    if units == "handle" then
        if type(v) ~= "string" or #v ~= 16 then return U end
        local bytes = {}
        for i = 1,16 do bytes[i] = string.format("%02x",string.byte(v,i)) end
        return table.concat(bytes)
    end
    if units == "hash" then return modelText(v) end
    if type(v) == "number" then return string.format("%.9g",v) end
    if type(v) == "boolean" then return tostring(v) end
    return U
end
-- Report once, including a failure after an initially successful sample.
-- Keep the compact ? in repeated fixed-width view and surface records.
local missing = {}
local function unavailable(name,reason)
    local key = if name:match("^CAMERA::SET_") or name:match("^CAMERA::CREATE_")
        or name == "CAMERA::RENDER_SCRIPT_CAMS" then attempt..name else name
    if not missing[key] then
        emit("probe",name.."=unavailable ok=0"..(reason or ""))
        missing[key] = true
    end
end
-- VISE 0.8.0 returned hex IDs in r9. Resolution says nothing about
-- argument layout or effect. Never dispatch an unresolved camera call.
local resolved = {}
local function resolves(name)
    if resolved[name] == nil then
        local ok,id = pcall(vise.native.resolve,name)
        resolved[name] = ok and modelText(id) ~= U
        if SCOUT then
            emit("probe",name.." resolve="..(if resolved[name] then id elseif ok then type(id) else "throw"))
        end
        if not resolved[name] then unavailable(name," return=unresolved") end
    end
    return resolved[name]
end
local function shape(result)
    if not result[1] then return "throw" end
    if result.n == 1 then return "void" end
    if type(result[2]) == "boolean" then return tostring(result[2]) end
    return type(result[2])
end
local function command(name,sig,...)
    if not resolves(name) then return false end
    local result = table.pack(pcall(call,name,sig,...))
    local first,second = ...
    local action = if name == "CAMERA::RENDER_SCRIPT_CAMS" or sig == "b->" then tostring(first)
        elseif name == "CAMERA::SET_CAM_ACTIVE" then tostring(second) else "set"
    local key = attempt..name..action
    if SCOUT and not seen[key] then
        emit("probe",name.." attempt="..attempt.." action="..action.." sig="..sig.." return="..shape(result))
        seen[key] = true
    end
    -- Explicit nil and no results are both normal for void commands.
    -- Only the subsequent observation can establish the effect.
    if not result[1] or result[2] == false then
        local reason = if not result[1] then "throw" else "false"
        unavailable(name," return="..reason)
        return false
    end
    return true
end
local function readable(sig,a,b,c)
    local ret = sig:match("->(.+)$")
    if ret == "b" then return type(a) == "boolean" end
    if ret == "h" then return type(a) == "string" and #a == 16 end
    if ret == "u64" then return modelText(a) ~= U end
    local function finite(v)
        return type(v) == "number" and math.abs(v) < math.huge
    end
    if ret == "v3" then return finite(a) and finite(b) and finite(c) end
    if not finite(a) then return false end
    if ret == "u32" then return a >= 0 and a <= 4294967295 and a == math.floor(a) end
    if ret == "i32" then return a == math.floor(a) and math.abs(a) <= 2147483647 end
    return true
end
local function read(name, sig, units, ...)
    if name:sub(1,8) == "CAMERA::" and not resolves(name) then return nil end
    local result = table.pack(pcall(call, name, sig, ...))
    if not result[1] or not readable(sig,result[2],result[3],result[4])
        or (units == "deg" and result[2] < 0) then
        unavailable(name,if PROVEN then nil else " return="..shape(result))
        return nil
    end
    local key = if units == "camera" or name:match("^CAMERA::GET_CAM_") or name:match("^CAMERA::IS_CAM_")
        then attempt..name else name
    if SCOUT and not seen[key] then
        local shape = {}
        for i = 2,math.min(result.n,if sig:sub(-2) == "v3" then 4 else 2) do
            local v = result[i]
            table.insert(shape, type(v) .. ":" .. probeText(v,units))
        end
        local detail = string.format("%s sig=%s candidate_units=%s raw=%s",name,sig,units,table.concat(shape,","))
        emit("probe",if PROVEN then detail else detail.." ok=1")
        seen[key] = true
    end
    return result[2], result[3], result[4]
end
local function vector(name, actor)
    local x,y,z = read(name, "h,b->v3", if name == "ENTITY::GET_ENTITY_COORDS" then "m" else "m/s", actor, false)
    if type(x) == "number" and type(y) == "number" and type(z) == "number" then return x,y,z end
    return nil
end
local EMPTY_HANDLE = string.rep("\0",16)
local function valid(h)
    return h ~= nil and h ~= EMPTY_HANDLE and vise.native.handle_valid(h)
end
-- Never clamp a bad read to an apparently valid coordinate or speed.
local function fixed(v, limit, format)
    if type(v) == "number" and (format ~= "%d" or (v >= 0 and v == math.floor(v))) and math.abs(v) <= limit then return string.format(format,v) end
    return "?"
end
local function coord(v)
    return fixed(v,100000,"%.3f")
end
local function clockText(hour,minute)
    return "hour="..fixed(hour,23,"%d").." minute="..fixed(minute,59,"%d")
end
local function placed(x,y,z,clock)
    local requested = if discover and not metroPlaced then TP else dest
    local xy = if x then math.sqrt((x-requested[1])^2+(y-requested[2])^2) else nil
    if PROVEN then
        local d = if x then math.sqrt((x-dest[1])^2+(y-dest[2])^2+(z-dest[3])^2) else nil
        emit("probe",string.format("placed x=%s y=%s z=%s req_x=%s req_y=%s req_z=%s d=%s %s",
            coord(x),coord(y),coord(z),coord(dest[1]),coord(dest[2]),coord(dest[3]),fixed(d,999999,"%.3f"),clock))
        return
    end
    emit("probe",string.format("placed x=%s y=%s z=%s req_x=%s req_y=%s req_z=%s xy=%s dz=%s %s done",
        coord(x),coord(y),coord(z),coord(requested[1]),coord(requested[2]),coord(requested[3]),
        fixed(xy,300000,"%.3f"),fixed(if z then z-requested[3] else nil,200000,"%.3f"),clock))
end
local function flag(v)
    return if v == true then "1" elseif v == false then "0" else "?"
end
local function degrees(v)
    local text = fixed(v,360,"%.2f")
    return if text == "360.00" or (not PROVEN and text == "-0.00") then "0.00" else text
end
local function heading(rad)
    return if type(rad) == "number" then math.deg(rad) % 360 else nil
end
local function delta(a,b)
    return math.abs((a-b+180)%360-180)
end
-- VISE 0.3.1 freecam.luau and vise_game.hpp. The setters take radians
-- (pitch, roll, yaw), then order and dirty flag. FOV alone is in degrees.
local ANIMATED, SCRIPTED = 0x397ED48C, 0x019286A9
local function render(on)
    local ease = on and attempt == "eased"
    return command("CAMERA::RENDER_SCRIPT_CAMS","b,b,i32,b,b,i32->",on,ease,if ease then 250 else 0,true,false,0)
end
local function aim(x,y,z)
    local pos = command("CAMERA::SET_CAM_COORD","i32,v3,b->",cam,x,y,z+1.5,true)
    local rot = command("CAMERA::SET_CAM_ROT","i32,v3,i32,b->",cam,math.rad(VIEW[2]),0,math.rad(VIEW[1]),2,true)
    local field = command("CAMERA::SET_CAM_FOV","i32,f32->",cam,VIEW[3])
    applied = applied and pos and rot and field
end
local function startCamera(label)
    attempt, applied, cameraMatches = label, false, false
    if SCOUT then emit("probe","attempt="..label.." begin") end
    if not anchor then unavailable("camera_position") return end
    -- Require the release path before acquiring a resource.
    for _,name in ipairs({"SET_CAM_ACTIVE","RENDER_SCRIPT_CAMS","DESTROY_CAM","DOES_CAM_EXIST"}) do
        if not resolves("CAMERA::"..name) then return end
    end
    local x,y,z = anchor[1],anchor[2],anchor[3]
    local params = label == "params" or label == "eased"
    local create = if params then "CAMERA::CREATE_CAMERA_WITH_PARAMS" else "CAMERA::CREATE_CAMERA"
    local handle
    if params then
        handle = read(create,"u32,v3,v3,f32,b,i32->i32","camera",SCRIPTED,x,y,z+1.5,
            math.rad(VIEW[2]),0,math.rad(VIEW[1]),VIEW[3],true,2)
    else
        handle = read(create,"u32,b->i32","camera",if label == "scripted" then SCRIPTED else ANIMATED,true)
    end
    if not handle or handle <= 0 then unavailable(create) return end
    cam = handle
    if read("CAMERA::DOES_CAM_EXIST","i32->b","bool",cam) ~= true then return end
    applied = true
    if label == "r8" then return end -- separate creation, aim and render in the trace
    if not params then aim(x,y,z) end
    if applied then applied = command("CAMERA::SET_CAM_ACTIVE","i32,b->",cam,true) end
    if applied then applied = render(true) end
end
local function stopCamera(failed)
    if not cam then return end
    if not render(false) then table.insert(failed,"RENDER_SCRIPT_CAMS") end
    if not command("CAMERA::SET_CAM_ACTIVE","i32,b->",cam,false) then table.insert(failed,"SET_CAM_ACTIVE") end
    if not command("CAMERA::DESTROY_CAM","i32,b->",cam,false) then table.insert(failed,"DESTROY_CAM") end
    local exists = read("CAMERA::DOES_CAM_EXIST","i32->b","bool",cam)
    if SCOUT then emit("probe","attempt="..attempt.." released="..cam.." exists="..flag(exists)) end
    if exists ~= false then table.insert(failed,"DOES_CAM_EXIST") end
    cam, applied = nil, false
end
-- Matched yard leads only. Stagger the r8 calls by two seconds, then
-- observe each render request for three seconds with a one-second gap.
-- The final, predeclared params attempt alone spans the measured window.
local trials = {"r8","activated","scripted","eased"}
local baselineStep = 0
local function prepareCamera(age,x,y,z)
    if not cameraStarted then
        cameraStarted = true
        if FULL7_CAMERA then
            anchor = {FULL7_CAMERA[1],FULL7_CAMERA[2],FULL7_CAMERA[3]-1.5}
        elseif x then anchor = {x,y,z} end
    end
    if attempt == "params" then return true end
    if not CAMERA_PROBE then
        if age >= CAMERA_DELAY then startCamera("params") end
        return false
    end
    if attempt == "game" then
        if age < 3 or t-trialAt < 1 then return false end
        trial, trialAt = trial+1, t
        startCamera(trials[trial] or "params")
    elseif attempt == "r8" and baselineStep < 2 then
        if t-trialAt < 2 then return false end
        trialAt, baselineStep = t, baselineStep+1
        if cam and applied then
            if baselineStep == 1 then aim(anchor[1],anchor[2],anchor[3])
            else applied = render(true) end
        end
    elseif t-trialAt >= 3 then
        local failed = {}
        stopCamera(failed)
        assert(#failed == 0,"trial release failed "..table.concat(failed,","))
        attempt, trialAt = "game", t
    end
    return false
end
local function observe(actor,model,x,y,z,yaw,paused)
    if SCOUT and cam and applied and not seen[attempt.."object"] and (attempt ~= "r8" or baselineStep == 1) then
        -- Inspect the object separately from the rendered view. A correct
        -- transform here does not imply the render switch took effect.
        read("CAMERA::GET_CAM_COORD","i32->v3","m",cam)
        read("CAMERA::GET_CAM_ROT","i32,i32->v3","rad",cam,2)
        read("CAMERA::GET_CAM_FOV","i32->f32","deg",cam)
        seen[attempt.."object"] = true
    end
    local pitch,roll,rot = read("CAMERA::GET_FINAL_RENDERED_CAM_ROT","i32->v3","rad",2)
    local cy = heading(rot)
    local cp = if type(pitch) == "number" then math.deg(pitch) else nil
    local fov = read("CAMERA::GET_FINAL_RENDERED_CAM_FOV","->f32","deg")
    local active = cam and read("CAMERA::IS_CAM_RENDERING","i32->b","bool",cam)
    local cx,cyPos,cz = read("CAMERA::GET_FINAL_RENDERED_CAM_COORD","->v3","m")
    local enabled = cam and read("CAMERA::IS_CAM_ACTIVE","i32->b","bool",cam)
    local game = read("CAMERA::IS_GAMEPLAY_CAM_RENDERING","->b","bool")
    local idle = read("CAMERA::IS_CINEMATIC_IDLE_CAM_RENDERING","->b","bool")
    local gp,gy,gf
    if not FULL7_CAMERA then
        local ignored
        gp,ignored,gy = read("CAMERA::GET_GAMEPLAY_CAM_ROT","i32->v3","rad",2)
        gf = read("CAMERA::GET_GAMEPLAY_CAM_FOV","->f32","deg")
    end
    emit("camera",string.format("attempt=%s x=%s y=%s z=%s roll=%s enabled=%s game=%s idle=%s gyaw=%s gpitch=%s gfov=%s",
        attempt,coord(cx),coord(cyPos),coord(cz),fixed(roll and math.deg(roll),180,"%.2f"),flag(enabled),flag(game),flag(idle),
        degrees(heading(gy)),fixed(gp and math.deg(gp),180,"%.2f"),fixed(gf,180,"%.2f")))
    local prev = read("MISC::GET_PREV_WEATHER_TYPE_HASH_NAME","->u32","hash32")
    local nextHash = read("MISC::GET_NEXT_WEATHER_TYPE_HASH_NAME","->u32","hash32")
    local frozen = read("MISC::_GET_WEATHER_TYPE_FROZEN","->b","bool")
    lastFrozen = frozen
    local rain = read("MISC::GET_RAIN_LEVEL","->f32","level")
    if rainLimitMs then
        local ms = math.floor((t-weatherAt)*1000)
        if lastRainAt and ms-lastRainAt > 500 then positiveAt = nil end
        lastRainAt = ms
        if type(rain) == "number" and rain > 0 and rain <= 100 then
            positiveAt = positiveAt or ms
        else
            if established and rain == 0 then gap = true end
            positiveAt = nil
        end
        rainReady = positiveAt and ms-positiveAt >= rainStableMs
        established = established or rainReady
    end
    local wet = read("MISC::_GET_RAIN_PUDDLE_LEVEL","->f32","level")
    local inside = read("INTERIOR::GET_INTERIOR_FROM_ENTITY","h->i32","id",ped)
    local water = read("ENTITY::IS_ENTITY_IN_WATER","h->b","bool",ped)
    local onCar = read("PED::IS_PED_ON_VEHICLE","h,b->b","bool",ped,false)
    local height = read("ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND","h,b->f32","m",actor,false)
    local loaded = x and read("ENTITY::HAS_COLLISION_LOADED_AROUND_POSITION","v3->b","bool",x,y,z)
    local rt = CONTROL and read("PAD::GET_CONTROL_NORMAL","i32,u32->f32","axis",0,CONTROL)
    local boat,car,seatIndex
    if model ~= U and actor ~= ped then
        seatIndex = read("PED::GET_SEAT_PED_IS_USING","h->i32","index",ped)
        boat = read("VEHICLE::IS_THIS_MODEL_A_BOAT","u64->b","bool",model)
        car = read("VEHICLE::IS_THIS_MODEL_A_CAR","u64->b","bool",model)
    end
    local tracking = phase == "settle" or phase == "lead" or phase == "live"
    if tracking then
        if not observed then observed = prev end
        weatherDrift = weatherDrift or not prev or prev ~= nextHash or prev ~= observed or frozen ~= true
    end
    emit("view",string.format("yaw=%s pitch=%s fov=%s active=%s prev=%s next=%s weather=%s frozen=%s rain=%s wet=%s paused=%s age_ms=%d s=%s",
        degrees(cy),fixed(cp,180,"%.2f"),fixed(fov,180,"%.2f"),flag(active),
        fixed(prev,4294967295,"%.0f"),fixed(nextHash,4294967295,"%.0f"),WEATHER,
        flag(frozen),fixed(rain,100,"%.6g"),fixed(wet,100,"%.3f"),flag(paused),math.floor((t-weatherAt)*1000),flag(tracking)))
    ground = if z and height and height >= 0 and coord(z-height) ~= "?" then z-height else nil
    emit("surface",string.format("id=%s interior=%s water=%s oncar=%s boat=%s car=%s seat=%s ground=%s snap=%s loaded=%s rt=%s cam=%s done",
        probeText(actor,"handle"),fixed(inside,2147483647,"%d"),flag(water),flag(onCar),flag(boat),flag(car),fixed(seatIndex,99,"%.0f"),
        coord(ground),flag(snap),flag(loaded),fixed(rt,1,"%.3f"),fixed(cam,2147483647,"%d")))
    local desired = if mobile and yaw then yaw+relative else VIEW[1]
    local grounded = if KIND == "on-foot" then ground ~= nil and math.abs(z-ground) <= 2 else snap == true
    local ref = if ROUTE then {x,y,z} else anchor
    local tolerance = if ROUTE then 1 else 0.01
    cameraMatches = (mobile or (cam ~= nil and applied and active == true and enabled == true
        and cx and ref and ref[1] and math.abs(cx-ref[1]) <= tolerance and math.abs(cyPos-ref[2]) <= tolerance
        and math.abs(cz-ref[3]-1.5) <= tolerance and roll and math.abs(math.deg(roll)) <= 0.01))
        and cy ~= nil and cp ~= nil and fov ~= nil and delta(cy,desired) <= 2
        and math.abs(cp-VIEW[2]) <= 2 and fov > 0 and math.abs(fov-VIEW[3]) <= 1
    latestView = CONFIRMED and cameraMatches and not taskBlocked and not unstreamed
        and tracking and not weatherDrift and paused == true and inside == 0 and loaded == true and water == false and onCar == false
        and (ROUTE ~= nil or grounded) and (not mobile or (seatIndex == -1 and boat == (KIND == "boat") and car == (KIND == "drive")))
        and (WEATHER ~= "RAIN" or (type(rain) == "number" and rain <= 100 and rain > 0))
        and (WEATHER ~= "CLEAR" or rain == 0)
    if discover and phase ~= "load" then
        unsafe = unsafe or water == true or onCar == true or unstreamed
    end
end
local function state()
    local p = read("PLAYER::GET_PLAYER_PED","i32->h","handle",0)
    local vehicle = read("PED::GET_VEHICLE_PED_IS_USING","h,b->h","handle",ped,false)
    local occupied = valid(vehicle)
    local actor = if occupied then vehicle else ped
    local exists = read("ENTITY::DOES_ENTITY_EXIST","h->b","bool",actor)
    local driver
    if occupied and not PROVEN then
        driver = read("VEHICLE::GET_PED_IN_VEHICLE_SEAT","h,i32->h","handle",vehicle,-1)
    end
    local model = modelText(read("ENTITY::GET_ENTITY_MODEL","h->u64","hash",actor))
    local x,y,z = vector("ENTITY::GET_ENTITY_COORDS",actor)
    local radians = read("ENTITY::GET_ENTITY_HEADING","h->f32","rad",actor)
    local yaw = heading(radians)
    local a,b,c = vector("ENTITY::GET_ENTITY_SPEED_VECTOR",actor)
    local speed = if a then math.sqrt(a*a+b*b+c*c) else nil
    local hour = read("CLOCK::GET_CLOCK_HOURS","->i32","hour")
    local minute = read("CLOCK::GET_CLOCK_MINUTES","->i32","minute")
    local paused = read("CLOCK::_IS_CLOCK_PAUSED","->b","bool")
    local clock = clockText(hour,minute)
    local seat = if vehicle == nil or (occupied and driver == nil) then U elseif driver == ped then "1" else "0"
    if not PROVEN then
        observe(actor,model,x,y,z,yaw,paused)
        latestView = latestView and x ~= nil and yaw ~= nil and hour == TIME[1] and minute == TIME[2]
            and (target == ped or driver == ped)
    end
    emit("sample",string.format("x=%s y=%s z=%s yaw=%s speed=%s %s actor=%s driver=%s model=%s",
        coord(x),coord(y),coord(z),degrees(yaw),fixed(speed,1000,"%.2f"),clock,
        if occupied then "vehicle" else "ped",seat,model))
    if SURVEY and not PROVEN and phase == "load" and attempts == 0 and not origin and x then origin = {x,y,z} end
    if not SCOUT and not taskBlocked then
        if (phase == "lead" or phase == "live") and not latestView then
            unavailable("verification")
        end
        assert(p == ped and exists == true and vehicle ~= nil,"actor lost")
        assert(x and type(yaw) == "number" and speed,"missing geometry")
        if phase ~= "load" then assert(hour == TIME[1] and minute == TIME[2] and paused == true,"clock drift") end
        if phase ~= "board" then assert(actor == target,"actor changed") end
        if phase == "settle" and KIND ~= "boat" then
            assert((x-TP[1])^2+(y-TP[2])^2+(z-TP[3])^2 < 16,"lost placement")
        end
        if phase == "settle" and t-since >= SETTLE then
            local diff = (yaw-START_YAW+180) % 360 - 180
            assert(math.abs(diff) <= 5,"wrong heading")
        end
        if target ~= ped and (driver ~= ped or model ~= MODEL) then
            latestView = false
            unavailable("occupancy")
        end
    end
    return actor,driver,model,speed,x,y,z,clock
end
local function transition(nextPhase)
    phase,since,stable = nextPhase,t,0
end
local function stream(point)
    dest = point
    call("STREAMING::SET_FOCUS_POS_AND_VEL","v3,v3->",point[1],point[2],point[3],0,0,0)
    local ok,started = pcall(call,"STREAMING::LOAD_SCENE_START_SPHERE","v3,f32,i32->b",point[1],point[2],point[3],60,0)
    loading = ok and started == true
    enqueue("suite "..ID.." LOAD_SCENE_START_SPHERE ok="..tostring(ok).." raw="..string.sub(tostring(started),1,64))
    call("STREAMING::REQUEST_COLLISION_AT_COORD","v3->",point[1],point[2],point[3])
    stable = 0
end
local function streamReady(age)
    assert(age < 20,"collision/load timeout")
    call("STREAMING::REQUEST_COLLISION_AT_COORD","v3->",dest[1],dest[2],dest[3])
    local scene = (PROVEN and not loading) or loading and call("STREAMING::IS_LOAD_SCENE_LOADED","->b") == true
    local collision = call("ENTITY::HAS_COLLISION_LOADED_AROUND_POSITION","v3->b",dest[1],dest[2],dest[3])
    stable = if scene and collision == true then stable+1 else 0
    if stable < 3 or age < 0.5 then return false end
    maxLoadMs = math.max(maxLoadMs,math.floor(age*1000))
    return true
end
local function clear()
    if loading then
        call("STREAMING::LOAD_SCENE_STOP","->")
        loading = false
    end
    call("STREAMING::CLEAR_FOCUS","->")
end
local function release(err)
    local failed = {}
    local function step(name, ...)
        local ok = if PROVEN then pcall(call,name,...) else command(name,...)
        if not ok then table.insert(failed, name:match("::(.+)")) end
    end
    if SURVEY and unsafe and origin then
        step("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",ped,origin[1],origin[2],origin[3],false,false,false,0)
    end
    stopCamera(failed)
    if weatherByUs then
        step("MISC::CLEAR_OVERRIDE_WEATHER","->")
        step("MISC::CLEAR_WEATHER_TYPE_PERSIST","->")
        step("MISC::_SET_WEATHER_TYPE_FROZEN","b->",false)
    end
    if pausedByUs then step("CLOCK::PAUSE_CLOCK","b->",false) end
    if held then step("ENTITY::FREEZE_ENTITY_POSITION","h,b->",ped,false) end
    if loading then step("STREAMING::LOAD_SCENE_STOP","->") end
    step("STREAMING::CLEAR_FOCUS","->")
    if pausedByUs or weatherByUs then
        local paused = read("CLOCK::_IS_CLOCK_PAUSED","->b","bool")
        local frozen = read("MISC::_GET_WEATHER_TYPE_FROZEN","->b","bool")
        if SCOUT then emit("probe","cleanup paused="..flag(paused).." frozen="..flag(frozen)) end
        if pausedByUs and paused ~= false then table.insert(failed,"clock") end
        if weatherByUs and frozen ~= false then table.insert(failed,"weather") end
    end
    if err then emit("failure",err) end
    if #failed > 0 then
        emit("failure","release failed "..table.concat(failed,","):sub(1,128).." done")
    elseif not err and SCOUT and not PROVEN and not mobile then
        -- Allow the renderer to switch back before the gate reloads the VM.
        transition("restored")
    else emit("release") end
end
local function pose(seconds)
    local a,b = ROUTE.points[1],ROUTE.points[2]
    local dx,dy,dz = b[1]-a[1],b[2]-a[2],b[3]-a[3]
    local f = seconds*ROUTE.speed/math.sqrt(dx*dx+dy*dy+dz*dz)
    assert(f < 1,"flight exhausted")
    local x,y,z = a[1]+f*dx,a[2]+f*dy,a[3]+f*dz
    call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",ped,x,y,z,false,false,false,0)
    if cam and applied then aim(x,y,z) end
end
local function environment(hour,minute,weather)
    call("CLOCK::SET_CLOCK_TIME","i32,i32,i32,b->",hour,minute,0,false)
    if PROVEN then
        call("CLOCK::PAUSE_CLOCK","b->",true)
        call("MISC::SET_WEATHER_TYPE","u32,b,b,b,f32,b,b->",vise.joaat(weather),true,true,false,0,false,false)
        call("MISC::_SET_WEATHER_TYPE_FROZEN","b->",true)
        return
    end
    assert(resolves("MISC::CLEAR_OVERRIDE_WEATHER") and resolves("MISC::CLEAR_WEATHER_TYPE_PERSIST")
        and resolves("MISC::_SET_WEATHER_TYPE_FROZEN") and resolves("CLOCK::PAUSE_CLOCK"),"no environment cleanup")
    pausedByUs = true
    assert(command("CLOCK::PAUSE_CLOCK","b->",true),"pause failed")
    weatherAt, observed, weatherDrift = t, nil, false
    weatherByUs = true
    assert(command("MISC::SET_WEATHER_TYPE","u32,b,b,b,f32,b,b->",vise.joaat(weather),true,true,false,0,false,false),"weather failed")
    assert(command("MISC::_SET_WEATHER_TYPE_FROZEN","b->",true),"freeze failed")
end
local function tick()
    if phase == "restored" then
        if t-since < 0.4 then return end
        local game = read("CAMERA::IS_GAMEPLAY_CAM_RENDERING","->b","bool")
        local idle = read("CAMERA::IS_CINEMATIC_IDLE_CAM_RENDERING","->b","bool")
        local pitch,_,yaw = read("CAMERA::GET_FINAL_RENDERED_CAM_ROT","i32->v3","rad",2)
        local fov = read("CAMERA::GET_FINAL_RENDERED_CAM_FOV","->f32","deg")
        emit("probe",string.format("restored game=%s idle=%s yaw=%s pitch=%s fov=%s",flag(game),flag(idle),
            degrees(heading(yaw)),fixed(pitch and math.deg(pitch),180,"%.2f"),fixed(fov,180,"%.2f")))
        transition("over")
        emit("release")
        return
    end
    if phase == "init" then
        if PROVEN and PROBE then
            emit("probe","unsupported:MISC::GET_CURR_WEATHER_STATE pointer-output camera=unknown indoors=unknown control=unknown")
        end
        ped = read("PLAYER::GET_PLAYER_PED","i32->h","handle",0)
        assert(valid(ped),"no player")
        target = ped
        environment(TIME[1],TIME[2],WEATHER)
        stream(DOOR or TP)
        transition("load")
        return
    end
    local age = t-since
    -- Keep flight motion and release on the tick clock. Only advance
    -- observation-dependent phases on fresh samples, never cached state.
    local sample = t >= nextSample
    local actor,driver,model,speed,x,y,z,clock
    if sample then
        nextSample = math.max(nextSample+SAMPLE_SECONDS,t)
        actor,driver,model,speed,x,y,z,clock = state()
    end
    if anchor and not ROUTE and applied and (attempt ~= "r8" or baselineStep > 0) then
        aim(anchor[1],anchor[2],anchor[3])
    end
    if ROUTE then
        if phase == "settle" and cam then pose(0)
        elseif phase == "lead" or phase == "live" then pose(t-moving) end
    end
    -- The warm-up has no scored interval. Finish through the normal release path.
    local done = if warmRain then sample and ((gap and rainReady) or lastRainAt >= rainLimitMs) else age >= 36
    if phase == "live" and done then
        assert(not PROBE or (dest ~= TP and not metroSince and not metroPlaced),"missing metro placement")
        if PROVEN then emit("probe","unsupported:VEHICLE::GET_PED_IN_VEHICLE_SEAT no occupied vehicle") end
        transition("over")
        release()
        return
    end
    if TASK and not taskBlocked and phase == "live" and age >= 3 and not taskSent and sample then
        if driver ~= ped or actor ~= target or model ~= MODEL or (KIND == "drive" and snap ~= true) then
            taskBlocked = true
            unavailable("occupancy")
            return
        end
        taskBlocked = not command("TASK::TASK_VEHICLE_DRIVE_STRAIGHT_TO_POINT","h,h,v3,f32,f32,u32,b->",
            ped,target,TASK[1],TASK[2],TASK[3],TASK[4],2,0,false)
        taskSent = true
    end
    if not sample then return end
    if phase == "load" then
        if discover and age >= 20 then
            -- A load miss says nothing about altitude. Keep the requested seed.
            maxLoadMs = math.floor(age*1000)
            unstreamed = true
            emit("probe","stream=unavailable ok=0")
        elseif not streamReady(age) then return end
        assert(actor == target,"unexpected occupant")
        local a,b,c = dest[1],dest[2],dest[3]
        if ROUTE then
            held = true
            call("ENTITY::FREEZE_ENTITY_POSITION","h,b->",ped,true)
            call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",ped,a,b,c,false,false,false,0)
        else
            local car = target ~= ped
            call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",target,a,b,c+(if car then 0.8 else 0.4),false,false,false,0)
            if car then
                snap = read("VEHICLE::SET_VEHICLE_ON_GROUND_PROPERLY","h,b,i32,b->b","bool",target,true,0,true)
            else
                if PROVEN then
                    call("ENTITY::PLACE_ENTITY_ON_GROUND_PROPERLY","h,b->b",target,false)
                else
                    snap = read("ENTITY::PLACE_ENTITY_ON_GROUND_PROPERLY","h,b->b","bool",target,false)
                end
            end
        end
        call("ENTITY::SET_ENTITY_HEADING","h,f32->",target,dest[4])
        transition("placed")
    elseif phase == "placed" then
        if age < 1 then return end
        local retry = discover and not unsafe and not unstreamed and attempts < 2 and ground ~= nil
            and (dest[3] == 0 or math.abs(z-dest[3]) > 2 or math.abs(z-ground) > 2)
        if SCOUT then
            if not PROVEN then emit("probe","ground="..(if ground then coord(ground) else "unavailable").." attempt="..tostring(attempts+1).." done") end
            if not retry then placed(x,y,z,clock) end
        else
            local distance = (x-dest[1])^2 + (y-dest[2])^2 + (z-dest[3])^2
            assert(distance < 16,"placement drift")
        end
        clear()
        if retry then
            -- Retry with fresh streaming and another full second after snap.
            -- The lift below the call site adds the remaining 0.4 m.
            attempts += 1
            local seed = ground+0.6
            stream({TP[1],TP[2],seed,TP[4]})
            transition("load")
            return
        end
        if not boardAt then
            boardAt = t
            emit("setup")
            transition("board")
        else transition("settle") end
    elseif phase == "board" then
        if TASK and not seen.boarding and not taskBlocked then
            local car = read("VEHICLE::GET_CLOSEST_VEHICLE","v3,f32,u64,i32->h","handle",x,y,z,8,MODEL,0)
            local idle = valid(car) and modelText(read("ENTITY::GET_ENTITY_MODEL","h->u64","hash",car)) == MODEL
                and read("VEHICLE::GET_PED_IN_VEHICLE_SEAT","h,i32->h","handle",car,-1) == EMPTY_HANDLE
            local velocity = idle and read("ENTITY::GET_ENTITY_SPEED","h->f32","m/s",car)
            if velocity and velocity >= 0 and velocity < 0.5 and
                command("TASK::TASK_WARP_PED_INTO_VEHICLE","h,h,i32->",ped,car,-1) then
                seen.boarding = car
                return
            end
            taskBlocked = true
        end
        if age < SETUP+1 then return end
        if KIND == "drive" or KIND == "boat" then
            stable = if actor ~= ped and driver == ped and model == MODEL and (not TASK or actor == seen.boarding) and speed and speed < 0.5 then stable+1 else 0
            if stable < 5 then
                if taskBlocked or age >= SETUP+10 then
                    taskBlocked = true
                    transition("settle")
                end
                return
            end
            target = actor
            if KIND == "drive" then
                stream(TP)
                transition("load")
            else transition("settle") end
        else transition("settle") end
    elseif phase == "settle" then
        if not PROVEN and not mobile and not prepareCamera(age,x,y,z) then return end
        stable = if SCOUT or (latestView and speed < 0.5) then stable+1 else 0
        if not SCOUT and age >= SETTLE+5 and stable < 5 then
            latestView = false
        elseif stable < 5 or age < SETTLE then return end
        if rainLimitMs and not warmRain and not rainReady and lastRainAt < rainLimitMs then return end
        emit("world_done","max_load_ms="..tostring(maxLoadMs))
        if PROVEN then emit("view_ready","created_cam=unknown camera=unknown")
        else
            emit("view_ready",string.format("created_cam=%s verified=%s applied=%s yaw=%s rel=%s pitch=%s fov=%s frozen=%s cx=%s cy=%s cz=%s",
                flag(cam ~= nil),flag(latestView == true),flag(cameraMatches == true and (mobile or applied)),degrees(VIEW[1]),degrees(relative),
                fixed(VIEW[2],89,"%.2f"),fixed(VIEW[3],180,"%.2f"),flag(lastFrozen),
                coord(anchor and anchor[1]),coord(anchor and anchor[2]),coord(anchor and anchor[3]+1.5)))
        end
        moving = t
        transition("lead")
    elseif phase == "lead" then
        if ROUTE then
            if age < 0.2 or (x and (x-TP[1])^2+(y-TP[2])^2+(z-TP[3])^2 < 1) then return end
        end
        emit("motion_ready")
        transition("live")
    elseif phase == "live" then
        if not SCOUT and not taskBlocked and not ROUTE and age < 3 then assert(speed < 0.5,"moved before guard") end
        if PROBE and age > 10 and dest == TP then
            WEATHER = "RAIN"
            environment(23,0,WEATHER)
            stream({-488,1252,6.5,math.pi/2})
            metroSince = t
        elseif metroSince and streamReady(t-metroSince) then
            call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",ped,dest[1],dest[2],dest[3]+0.4,false,false,false,0)
            call("ENTITY::SET_ENTITY_HEADING","h,f32->",ped,dest[4])
            clear()
            metroSince,metroPlaced = nil,t
        elseif metroPlaced and t-metroPlaced >= 1 then
            -- Fresh sample after both the 23:00 RAIN request and the metro move.
            placed(x,y,z,clock)
            metroPlaced = nil
        end
    end
end
vise.on_tick(function(dt)
    if phase == "over" then flush() return end
    if type(dt) == "number" and dt > 0 then t += dt end
    local ok,err = pcall(tick)
    if not ok then
        phase = "over"
        pcall(release,string.sub(string.gsub(tostring(err),"[^ -~]","?"),-128).." done")
    end
    flush()
end)
