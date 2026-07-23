-- Demo plugin: exercises every plugin-API capability in one small file.
-- Copy to ~/.config/FileManager/plugins/demo.lua to try it.

return {
  name = "Demo",
  version = "1.0",
  description = "Sample plugin exercising every capability group",

  setup = function(api)
    api.log("demo setup complete, current dir is " .. api.current_dir())

    -- Event hooks
    api.on("dir-changed", function(ev) api.log("dir-changed -> " .. ev.dir) end)
    api.on("files-deleted", function(ev) api.log(#ev.paths .. " file(s) deleted") end)
    api.on("file-renamed", function(ev) api.log(ev.from .. " -> " .. ev.to) end)

    -- Menu action: confirm + report selection count
    api.add_menu_action("Count Selected", function(ctx)
      api.confirm("Count Selected", #ctx.selected .. " item(s) selected.", function() end)
    end)

    -- Menu action: run an external command asynchronously
    api.add_menu_action("Git Status Here", function(ctx)
      api.spawn("git", { "-C", ctx.dir, "status", "--short" }, function(code, stdout, stderr)
        api.log("git status exited " .. code .. ": " .. (stdout ~= "" and stdout or stderr))
      end)
    end)

    -- Custom column: file extension, computed from the path string alone
    api.add_column("Ext", function(path)
      return path:match("%.([%w]+)$") or ""
    end)
  end,
}
