-- WirePlumber 0.5.19+. A request belongs to a live recording node. Losing
-- that node (including mixer exit) releases the policy and restores visibility.
local utils = require ("common-utils")
local linking = require ("linking-utils")
local pm = PermissionManager ()
local owner, selected
local request = "voicemeter.mixer-only"
local status = "voicemeter.policy"
local function recording (p)
  return p["media.class"] == "Audio/Source" or p["media.class"] == "Audio/Source/Virtual"
end

-- Only handle ordinary unrestricted clients. Never replace a portal, sandbox,
-- or administrator-supplied permission manager with a more permissive one.
pm:set_default_permissions (Perm.ALL)
pm:add_interest_match (function (_, client, node)
  if owner and client["bound-id"] ~= owner and tonumber(node.properties["client.id"]) ~= owner then
    return Perm.NONE
  end
  return Perm.ALL
end, Interest { type = "node", Constraint { "media.class", "c", "Audio/Source", "Audio/Source/Virtual" } })
pm:activate (Features.ALL)
SimpleEventHook {
  name = "voicemeter/access",
  after = { "client/find-config-access", "client/find-flatpak-access", "client/find-snap-access", "client/find-portal-access" },
  before = "client/find-default-access",
  interests = { EventInterest { Constraint { "event.type", "=", "select-access" } } },
  execute = function (event)
    local client = event:get_subject ()
    local p = client.properties
    local access = utils.get_client_access(p)
    local effective = event:get_data("effective-access") or access
    if (access == "default" or access == "unrestricted") and not p["wireplumber.daemon"]
        and not event:get_data("permission-manager") and not event:get_data("default-permissions")
        and (effective == "default" or effective == "unrestricted") then
      event:set_data("permission-manager", pm)
    end
  end
}:register()

SimpleEventHook {
  name = "voicemeter/mode",
  interests = {
    EventInterest { Constraint { "event.type", "c", "node-added", "node-removed", "metadata-added" } },
    EventInterest { Constraint { "event.type", "=", "metadata-changed" },
      Constraint { "metadata.name", "=", "default" }, Constraint { "event.subject.key", "=", request } }
  },
  execute = function (event)
    local md = utils.get_default_metadata_object()
    if not md then return end
    local id, client
    for node in utils.get_object_manager("node"):iterate() do
      local p = node.properties
      if recording(p) and p["node.link-group"] == "voicemeter" and md:find(node["bound-id"], request) == p["object.serial"] then
        id, client = node["bound-id"], tonumber(p["client.id"])
        break
      end
    end
    if selected ~= id or owner ~= client then
      selected, owner = id, client
      pm:update_permissions()
      event:get_source():call("schedule-rescan", "linking")
    end
    local state = owner and tostring(selected) or "off"
    if md:find(0,status) ~= state then md:set(0,status,"Spa:String",state) end
  end
}:register()

-- A hidden target can still be requested by name. Override policy-managed
-- capture links before WirePlumber creates them, including active streams.
SimpleEventHook {
  name = "voicemeter/capture",
  after = "linking/find-best-target", before = "linking/prepare-link",
  interests = { EventInterest { Constraint { "event.type", "=", "select-target" } } },
  execute = function (event)
    if not owner then return end
    local _, om, si, props, flags, target = linking:unwrap_select_target_event(event)
    local node = si:get_associated_proxy("node")
    if not node or node.properties["media.class"] ~= "Stream/Input/Audio"
        or tonumber(node.properties["client.id"]) == owner then return end
    local dest = target and target:get_associated_proxy("node")
    if dest and recording(dest.properties) and tonumber(dest.properties["client.id"]) == owner then return end
    local fallback = om:lookup { type = "SiLinkable", Constraint { "node.id", "=", tostring(selected) } }
    if fallback then
      flags.has_defined_target = true
      flags.has_node_defined_target = false
      flags.can_passthrough = false
      event:set_data("target", fallback)
    else
      event:stop_processing()
    end
  end
}:register()
