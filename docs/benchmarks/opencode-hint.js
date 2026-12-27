// The hook of assets/claude-hint for OpenCode, so that a model that runs there can be measured with it.
import { spawnSync } from "node:child_process"

const names = { shell: "Bash", grep: "Grep" }

export default {
  id: "scia-hint",
  async setup(ctx) {
    await ctx.tool.hook("execute.after", (event) => {
      const asksScia = event.tool === "execute" && /scia\W+(refs|inspect|calls|find|definition)\b/.test(event.input?.code)
      const tool = asksScia ? "mcp__scia__refs" : names[event.tool]
      if (!tool || event.status !== "completed") return
      const content = event.result.content ?? []
      const input = {
        session_id: event.sessionID, cwd: process.env.PWD, hook_event_name: "PostToolUse", tool_name: tool,
        tool_input: event.input, tool_response: content.map((part) => part.text ?? ""),
      }
      const env = { ...process.env, XDG_RUNTIME_DIR: process.env.TMPDIR }
      const said = spawnSync("scia", ["hint"], { input: JSON.stringify(input), env, encoding: "utf8", timeout: 5000 }).stdout
      if (!said) return
      const text = JSON.parse(said).hookSpecificOutput.additionalContext
      event.result = { ...event.result, content: [...content, { type: "text", text: `<system-reminder>${text}</system-reminder>` }] }
    })
  },
}
