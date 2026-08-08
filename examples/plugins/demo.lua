-- Demo plugin: exercises every plugin-API capability in one small file.
-- Copy to ~/.config/FileManager/plugins/demo.lua to try it.

return {
  name = "Demo",
  version = "1.0",
  description = "Sample plugin exercising every capability group",
  -- Declares both gated capabilities this plugin actually uses: writing
  -- (via "Leave a Note Here") and spawning a process (via "Git Status
  -- Here"). Without this, both of those calls would be denied - see
  -- docs/plugin-api.md's "Permissions" section.
  permissions = { "fs.write", "process" },

  setup = function(api)
    api.log("demo setup complete, current dir is " .. api.current_dir())
    api.log(#api.selected_paths() .. " item(s) currently selected")

    -- Event hooks (all five)
    api.on("startup", function() api.log("app started") end)
    api.on("dir-changed", function(ev) api.log("dir-changed -> " .. ev.dir) end)
    api.on("files-deleted", function(ev) api.log(#ev.paths .. " file(s) deleted") end)
    api.on("files-pasted", function(ev) api.log(#ev.paths .. " file(s) pasted into " .. ev.dest) end)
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

    -- Menu action: prompt for text, write it to a note file, read it back,
    -- refresh the view so the new file shows up, then navigate - here, back
    -- to the same directory, as a stand-in for jumping to a computed path.
    api.add_menu_action("Leave a Note Here", function(ctx)
      api.prompt("Leave a Note", "", function(text)
        local path = ctx.dir .. "/.demo-note.txt"
        local ok, write_err = api.write_file(path, text)
        if not ok then
          api.log("write_file failed: " .. write_err)
          return
        end
        local contents, read_err = api.read_file(path)
        if contents then
          api.log("note saved and read back: " .. contents)
        else
          api.log("read_file failed: " .. read_err)
        end
        api.refresh()
        api.navigate(ctx.dir)
      end)
    end)

    -- Custom column: file extension, computed from the path string alone
    api.add_column("Ext", function(path)
      return path:match("%.([%w]+)$") or ""
    end)
  end,
}
