-- EmuWiz Museum Explore: the fixed activation player for MAME.
--
-- It carries out a short list of checked steps that EmuWiz wrote into the
-- disposable session folder, and nothing else. The list is data: every line is
-- matched against one of the four forms below and a line that does not match
-- stops the session. Nothing outside the running machine is changed.
--
--   switch|PORT|MASK|VALUE                        a cabinet switch, at power-on
--   press|FRAME|FRAMES|PORT|MASK                  a button, held for FRAMES
--   write|FIRST|LAST|AREA|ADDRESS|WIDTH|VALUE|EXPECT|PCBELOW
--                                                 AREA is "memory" or a loaded
--                                                 region; repeated each frame
--                                                 from FIRST to LAST
--   restart|FRAME                                 a soft reset
if _G.emuwiz_explore then return end
_G.emuwiz_explore = true

local folder = os.getenv("EMUWIZ_EXPLORE_FOLDER")
local machine = manager.machine
local frame, finished, steps, last = 0, false, {}, 0
local checked = {}

local function tell(word, text)
  local f = io.open(folder .. "/explore-result.txt", "w")
  if f then f:write(word, "\n", text or "", "\n"); f:close() end
end

local function refuse(text)
  if finished then return end
  finished = true
  tell("refused", text)
  machine:exit()
end

local function number(text)
  local n = math.tointeger(tonumber(text))
  if not n or n < 0 then error("bad number") end
  return n
end

local function parse(line)
  local p = {}
  for part in (line .. "|"):gmatch("([^|]*)|") do p[#p + 1] = part end
  if p[1] == "switch" and #p == 4 then
    return { do_ = "switch", at = 1, port = p[2], mask = number(p[3]), value = number(p[4]) }
  elseif p[1] == "press" and #p == 5 then
    return { do_ = "press", at = number(p[2]), frames = number(p[3]), port = p[4], mask = number(p[5]) }
  elseif p[1] == "write" and #p == 9 then
    return { do_ = "write", at = number(p[2]), last = number(p[3]), area = p[4], address = number(p[5]),
      width = number(p[6]), value = number(p[7]), expect = p[8] ~= "-" and number(p[8]) or nil,
      below = p[9] ~= "-" and number(p[9]) or nil }
  elseif p[1] == "restart" and #p == 2 then
    return { do_ = "restart", at = number(p[2]) }
  end
  error("not a known step")
end

local function field(step)
  local port = machine.ioport.ports[step.port]
  local f = port and port:field(step.mask)
  if not f then error("the game has no control " .. step.port .. " " .. string.format("%x", step.mask)) end
  return f
end

local function area(step)
  if step.area == "memory" then return machine.devices[":maincpu"].spaces["program"] end
  local region = machine.memory.regions[step.area]
  if not region or step.address + step.width > region.size then error("the game has no area " .. step.area) end
  return region
end

local READ = { [1] = "read_u8", [2] = "read_u16", [4] = "read_u32" }
local WRITE = { [1] = "write_u8", [2] = "write_u16", [4] = "write_u32" }

local function counter()
  local state = machine.devices[":maincpu"].state
  local r = state["CURPC"] or state["PC"] or state["GENPC"]
  return r and r.value or 0
end

local function write(step)
  if step.below and counter() >= step.below then return end
  local where = area(step)
  -- A loaded program area is checked once per place, before its first change.
  local program = step.area ~= "memory"
  local place = step.area .. ":" .. step.address .. ":" .. step.width
  local done = step.checked
  if program then done = checked[place] end
  if not done then
    if step.expect then
      local found = where[READ[step.width]](where, step.address)
      if found ~= step.expect then
        error(string.format("at %x this copy has %x where the tested game has %x", step.address, found, step.expect))
      end
      step.checked = true
      checked[place] = true
    elseif program then
      error(string.format("a change at %x was not checked first", step.address))
    end
  end
  where[WRITE[step.width]](where, step.address, step.value)
end

local function run()
  frame = frame + 1
  for _, s in ipairs(steps) do
    if s.do_ == "press" and s.live and frame >= s.at + s.frames then
      s.live:clear_value()
      s.live = nil
    end
  end
  for _, s in ipairs(steps) do
    if s.do_ == "press" and frame >= s.at and frame < s.at + s.frames then
      s.live = s.live or field(s)
      s.live:set_value(1)
    elseif s.do_ == "write" and frame >= s.at and frame <= s.last then
      write(s)
    elseif s.do_ == "switch" and frame == 1 then
      field(s).user_value = s.value
    elseif s.do_ == "restart" and frame == s.at then
      machine:soft_reset()
    end
  end
  if frame == last then
    tell("ready")
    machine:popmessage("EmuWiz: the hidden feature is open. The controls are yours.")
  end
end

local ok, why = pcall(function()
  for line in io.lines(folder .. "/explore-steps.txt") do
    local s = parse(line)
    steps[#steps + 1] = s
    -- A value held for the whole session does not delay "ready".
    last = math.max(last, s.at + (s.frames and s.frames < 3600 and s.frames or 0) + 1)
  end
end)
if not ok then refuse(tostring(why)) return end

local function tick()
  if finished then return end
  local good, problem = pcall(run)
  if not good then refuse(tostring(problem)) end
end
if emu.add_machine_frame_notifier then
  -- Kept in a global: the notifier ends when nothing refers to it.
  _G.emuwiz_explore_notifier = emu.add_machine_frame_notifier(tick)
else
  emu.register_frame_done(tick, "emuwiz_explore")
end
