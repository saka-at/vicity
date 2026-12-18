-- One instance from placement through release. dt is a script clock, not UTC.
local SCOUT, START_YAW = @SCOUT@, @START_YAW@
local ID, KIND, PROBE = "@ID@", "@MODE@", @PROBE@
local TP, DOOR, TIME, WEATHER, ROUTE = @TP@, @DOOR@, @TIME@, @WEATHER@, @ROUTE@
local MODEL, SETTLE, SETUP = "@MODEL@", @SETTLE@, @SETUP@
-- Script seconds between observer reads. Compare to receipt gaps before tuning.
local SAMPLE_SECONDS = 0.1
local t, seq, nextSample = 0, 0, 0
local maxLoadMs, metroSince, metroPlaced = 0, nil, nil
local phase, since, stable = "init", 0, 0
local ped, target, cam, dest, moving, boardAt
local loading, held = false, false
local U = "unknown"
local function emit(event, data)
    -- VISE passed 256 payload bytes. Budget nine digits for each counter.
    assert(seq < 999999999 and t < 1000000, "trace counter overflow")
    seq += 1
    vise.log(string.format("S93 run=%s seq=%d tick_ms=%d event=%s %s", ID, seq, math.floor(t*1000), event, data or ""))
end
local function call(name, sig, ...)
    return vise.native.call(name, sig, ...)
end
-- Scalar and by-value vector candidates from co-op. Enable timed use only
-- after checking this VISE build. Never pass native output pointers.
local seen = {}
local function modelText(value)
    if type(value) == "string" and #value == 18 and value:match("^0x%x+$") then return value end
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
local function read(name, sig, units, ...)
    local result = table.pack(pcall(call, name, sig, ...))
    if SCOUT and not seen[name] then
        local shape = {}
        local ok = result[1] and result[2] ~= nil
        if ok then
            for i = 2,math.min(result.n,if units == "m" or units == "m/s" then 4 else 2) do
                local v = result[i]
                table.insert(shape, type(v) .. ":" .. probeText(v,units))
            end
        end
        emit("probe", (if ok then name else "unsupported:" .. name) .. " sig=" .. sig .. " candidate_units=" .. units .. " raw=" .. table.concat(shape, ","))
        seen[name] = true
    end
    if not result[1] then return nil end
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
    if type(v) == "number" and (format ~= "%d" or v >= 0) and math.abs(v) <= limit then return string.format(format,v) end
    return "?"
end
local function coord(v)
    return fixed(v,100000,"%.3f")
end
local function clockText(hour,minute)
    return "hour="..fixed(hour,23,"%d").." minute="..fixed(minute,59,"%d")
end
local function placed(x,y,z,clock)
    local d = if x then math.sqrt((x-dest[1])^2+(y-dest[2])^2+(z-dest[3])^2) else nil
    emit("probe",string.format("placed x=%s y=%s z=%s req_x=%s req_y=%s req_z=%s d=%s %s",
        coord(x),coord(y),coord(z),coord(dest[1]),coord(dest[2]),coord(dest[3]),fixed(d,999999,"%.3f"),clock))
end
local function state()
    local p = read("PLAYER::GET_PLAYER_PED","i32->h","handle",0)
    local vehicle = read("PED::GET_VEHICLE_PED_IS_USING","h,b->h","handle",ped,false)
    local occupied = valid(vehicle)
    local actor = if occupied then vehicle else ped
    local exists = read("ENTITY::DOES_ENTITY_EXIST","h->b","bool",actor)
    local driver
    if occupied then
        driver = read("VEHICLE::GET_PED_IN_VEHICLE_SEAT","h,i32->h","handle",vehicle,-1)
    end
    local model = modelText(read("ENTITY::GET_ENTITY_MODEL","h->u64","hash",actor))
    local x,y,z = vector("ENTITY::GET_ENTITY_COORDS",actor)
    local radians = read("ENTITY::GET_ENTITY_HEADING","h->f32","rad",actor)
    local yaw = if type(radians) == "number" then math.deg(radians) % 360 else nil
    local a,b,c = vector("ENTITY::GET_ENTITY_SPEED_VECTOR",actor)
    local speed = if a then math.sqrt(a*a+b*b+c*c) else nil
    local hour = read("CLOCK::GET_CLOCK_HOURS","->i32","hour")
    local minute = read("CLOCK::GET_CLOCK_MINUTES","->i32","minute")
    local paused = read("CLOCK::_IS_CLOCK_PAUSED","->b","bool")
    local clock = clockText(hour,minute)
    local seat = if vehicle == nil or (occupied and driver == nil) then U elseif driver == ped then "1" else "0"
    local degrees = fixed(yaw,360,"%.2f")
    if degrees == "360.00" then degrees = "0.00" end
    emit("sample",string.format("x=%s y=%s z=%s yaw=%s speed=%s %s actor=%s driver=%s model=%s",
        coord(x),coord(y),coord(z),degrees,fixed(speed,1000,"%.2f"),clock,
        if occupied then "vehicle" else "ped",seat,model))
    if not SCOUT then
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
        if target ~= ped then assert(driver == ped and model == MODEL,"seat/model lost") end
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
    vise.log("suite "..ID.." LOAD_SCENE_START_SPHERE ok="..tostring(ok).." raw="..tostring(started))
    call("STREAMING::REQUEST_COLLISION_AT_COORD","v3->",point[1],point[2],point[3])
    stable = 0
end
local function streamReady(age)
    assert(age < 20,"collision/load timeout")
    call("STREAMING::REQUEST_COLLISION_AT_COORD","v3->",dest[1],dest[2],dest[3])
    local scene = not loading or call("STREAMING::IS_LOAD_SCENE_LOADED","->b") == true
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
local function release()
    local failed = {}
    local function step(name, ...)
        if not pcall(call, name, ...) then table.insert(failed, name) end
    end
    if cam then step("CAMERA::RENDER_SCRIPT_CAMS","b,b,i32,b,b,i32->",false,false,0,true,false,0) end
    if held then step("ENTITY::FREEZE_ENTITY_POSITION","h,b->",ped,false) end
    if loading then step("STREAMING::LOAD_SCENE_STOP","->") end
    step("STREAMING::CLEAR_FOCUS","->")
    if #failed == 0 then emit("release") else emit("failure","release failed "..table.concat(failed,",")) end
end
local function pose(seconds)
    local a,b = ROUTE.points[1],ROUTE.points[2]
    local dx,dy,dz = b[1]-a[1],b[2]-a[2],b[3]-a[3]
    local f = seconds*ROUTE.speed/math.sqrt(dx*dx+dy*dy+dz*dz)
    assert(f < 1,"flight exhausted")
    local x,y,z = a[1]+f*dx,a[2]+f*dy,a[3]+f*dz
    call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",ped,x,y,z,false,false,false,0)
    call("CAMERA::SET_CAM_COORD","i32,v3,b->",cam,x,y,z+1.5,true)
    call("CAMERA::SET_CAM_ROT","i32,v3,i32,b->",cam,-0.15,0,TP[4],2,true)
end
local function environment(hour,minute,weather)
    call("CLOCK::SET_CLOCK_TIME","i32,i32,i32,b->",hour,minute,0,false)
    call("CLOCK::PAUSE_CLOCK","b->",true)
    call("MISC::SET_WEATHER_TYPE","u32,b,b,b,f32,b,b->",vise.joaat(weather),true,true,false,0,false,false)
    call("MISC::_SET_WEATHER_TYPE_FROZEN","b->",true)
end
local function tick()
    if phase == "init" then
        if PROBE then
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
    if ROUTE then
        if phase == "settle" then pose(0)
        elseif phase == "lead" or phase == "live" then pose(t-moving) end
    end
    if phase == "live" and age >= 36 then
        if SCOUT and not seen["VEHICLE::GET_PED_IN_VEHICLE_SEAT"] then emit("probe","unsupported:VEHICLE::GET_PED_IN_VEHICLE_SEAT no occupied vehicle") end
        transition("over")
        release()
        return
    end
    if not sample then return end
    if phase == "load" then
        if not streamReady(age) then return end
        local a,b,c = dest[1],dest[2],dest[3]
        if ROUTE then
            held = true
            call("ENTITY::FREEZE_ENTITY_POSITION","h,b->",ped,true)
            cam = call("CAMERA::CREATE_CAMERA","u32,b->i32",0x397ED48C,true)
            assert(type(cam) == "number" and cam ~= 0,"camera fallback")
            pose(0)
            call("CAMERA::RENDER_SCRIPT_CAMS","b,b,i32,b,b,i32->",true,false,0,true,false,0)
        else
            local car = target ~= ped
            call("ENTITY::SET_ENTITY_COORDS_NO_OFFSET","h,v3,b,b,b,f32->",target,a,b,c+(if car then 0.8 else 0.4),false,false,false,0)
            if car then
                call("VEHICLE::SET_VEHICLE_ON_GROUND_PROPERLY","h,b,i32,b->b",target,true,0,true)
            else
                call("ENTITY::PLACE_ENTITY_ON_GROUND_PROPERLY","h,b->b",target,false)
            end
        end
        call("ENTITY::SET_ENTITY_HEADING","h,f32->",target,dest[4])
        transition("placed")
    elseif phase == "placed" then
        if age < 1 then return end
        if SCOUT then placed(x,y,z,clock) else
            local distance = (x-dest[1])^2 + (y-dest[2])^2 + (z-dest[3])^2
            assert(distance < 16,"placement drift")
        end
        clear()
        if not boardAt then
            boardAt = t
            emit("setup")
            transition("board")
        else transition("settle") end
    elseif phase == "board" then
        if age < SETUP+1 then return end
        if KIND == "drive" or KIND == "boat" then
            stable = if actor ~= ped and driver == ped and model == MODEL and speed < 0.5 then stable+1 else 0
            if stable < 5 then return end
            target = actor
            if KIND == "drive" then
                stream(TP)
                transition("load")
            else transition("settle") end
        else transition("settle") end
    elseif phase == "settle" then
        stable = if SCOUT or speed < 0.5 then stable+1 else 0
        if stable < 5 or age < SETTLE then return end
        emit("world_done","max_load_ms="..tostring(maxLoadMs))
        emit("view_ready","created_cam="..(if cam then "1" else U).." camera=unknown")
        moving = t
        transition("lead")
    elseif phase == "lead" then
        if ROUTE then
            if age < 0.2 or (x-TP[1])^2+(y-TP[2])^2+(z-TP[3])^2 < 1 then return end
        end
        emit("motion_ready")
        transition("live")
    elseif phase == "live" then
        if not SCOUT and not ROUTE and age < 3 then assert(speed < 0.5,"moved before guard") end
        if PROBE and age > 10 and dest == TP then
            environment(23,0,"RAIN")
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
    if phase == "over" then return end
    if type(dt) == "number" and dt > 0 then t += dt end
    local ok,err = pcall(tick)
    if not ok then
        phase = "over"
        pcall(emit,"failure",tostring(err))
        pcall(release)
    end
end)
