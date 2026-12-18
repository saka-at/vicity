-- One instance from placement through release. dt is a script clock, not UTC.
local SCOUT, START_YAW = @SCOUT@, @START_YAW@
local ID, KIND, PROBE = "@ID@", "@MODE@", @PROBE@
local TP, DOOR, TIME, WEATHER, ROUTE = @TP@, @DOOR@, @TIME@, @WEATHER@, @ROUTE@
local MODEL, SETTLE, SETUP = "@MODEL@", @SETTLE@, @SETUP@
-- Script seconds between observer reads. Compare to receipt gaps before tuning.
local SAMPLE_SECONDS = 0.1
local t, seq, nextSample = 0, 0, 0
local maxLoadMs, metroSince = 0, nil
local phase, since, stable = "init", 0, 0
local ped, target, cam, dest, moving, boardAt
local loading, held = false, false
local U = "unknown"
local function emit(event, data)
    seq += 1
    vise.log(string.format("S93 run=%s seq=%d tick_ms=%d event=%s %s", ID, seq, math.floor(t*1000), event, data or ""))
end
local function call(name, sig, ...)
    return vise.native.call(name, sig, ...)
end
-- Scalar and by-value vector candidates from co-op. Enable timed use only
-- after checking this VISE build. Never pass native output pointers.
local seen = {}
-- Never use tostring's exponent form for numeric u64 values. Preserve
-- decimal strings verbatim if VISE supplies an exact representation.
local function modelText(value)
    if type(value) == "number" then return string.format("%.0f",value) end
    return tostring(value)
end
local function read(name, sig, units, ...)
    local result = table.pack(pcall(call, name, sig, ...))
    if SCOUT and not seen[name] then
        local shape = {}
        for i = 2, result.n do
            local v = result[i]
            table.insert(shape, typeof(v) .. ":" .. (if units == "hash" then modelText(v) else tostring(v)))
            if type(v) == "table" then
                for k, item in pairs(v) do
                    table.insert(shape, tostring(k) .. "=" .. tostring(item))
                end
            end
        end
        local ok = result[1] and result[2] ~= nil
        emit("probe", (if ok then name else "unsupported:" .. name) .. " sig=" .. sig .. " candidate_units=" .. units .. " raw=" .. table.concat(shape, ","))
        seen[name] = true
    end
    if not result[1] then return nil end
    return result[2], result[3], result[4]
end
local function vector(name, actor)
    local x,y,z = read(name, "h,b->v3", if name == "ENTITY::GET_ENTITY_COORDS" then "m" else "m/s", actor, false)
    if type(x) == "table" then x,y,z = x.x or x[1],x.y or x[2],x.z or x[3]
    elseif type(x) == "vector" then x,y,z = x.X,x.Y,x.Z end
    if type(x) == "number" and type(y) == "number" and type(z) == "number" then return x,y,z end
    return nil
end
local function valid(h)
    return h ~= nil and vise.native.handle_valid(h)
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
    local rawModel = read("ENTITY::GET_ENTITY_MODEL","h->u64","hash",actor)
    local model = if rawModel then modelText(rawModel) else U
    local x,y,z = vector("ENTITY::GET_ENTITY_COORDS",actor)
    local yaw = read("ENTITY::GET_ENTITY_HEADING","h->f32","rad",actor)
    local a,b,c = vector("ENTITY::GET_ENTITY_SPEED_VECTOR",actor)
    local speed = if a then math.sqrt(a*a+b*b+c*c) else nil
    local hour = read("CLOCK::GET_CLOCK_HOURS","->i32","hour")
    local minute = read("CLOCK::GET_CLOCK_MINUTES","->i32","minute")
    local paused = read("CLOCK::_IS_CLOCK_PAUSED","->b","bool")
    do
        local fields = {actor=actor or U,x=x or U,y=y or U,z=z or U,yaw=yaw or U,speed=speed or U,
            ped=ped,vehicle=vehicle or U,model=model or U,driver=driver or U,camera=U,created_cam=cam or U,
            paused=if paused == nil then U else paused,hour=hour or U,minute=minute or U,weather=U,indoors=U}
        local parts = {}
        for k,v in pairs(fields) do table.insert(parts,k.."="..tostring(v)) end
        emit("sample",table.concat(parts," "))
    end
    if not SCOUT then
        assert(p == ped and exists == true and vehicle ~= nil,"actor lost")
        assert(x and type(yaw) == "number" and speed,"missing geometry")
        if phase ~= "load" then assert(hour == TIME[1] and minute == TIME[2] and paused == true,"clock drift") end
        if phase ~= "board" then assert(actor == target,"actor changed") end
        if phase == "settle" and KIND ~= "boat" then
            assert((x-TP[1])^2+(y-TP[2])^2+(z-TP[3])^2 < 16,"lost placement")
        end
        if phase == "settle" and t-since >= SETTLE then
            local diff = yaw-START_YAW
            assert(math.abs(math.atan2(math.sin(diff),math.cos(diff))) <= math.rad(5),"wrong heading")
        end
        if target ~= ped then assert(driver == ped and model == MODEL,"seat/model lost") end
    end
    return actor,driver,model,speed,x,y,z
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
    local actor,driver,model,speed,x,y,z
    if sample then
        nextSample = math.max(nextSample+SAMPLE_SECONDS,t)
        actor,driver,model,speed,x,y,z = state()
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
        if not SCOUT then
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
        emit("view_ready","created_cam="..tostring(cam or U).." camera=unknown")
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
            metroSince = nil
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
