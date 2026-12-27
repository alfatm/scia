// Tells the agent of scia after a text search for the name of a symbol, as the plugin in assets/claude-hint does.
// `scia hint` decides whether there is something to say, and reads what the hook of Claude Code gives.
// Written by `scia setup`. To turn it off, add "-scia-hint" to `plugins` in opencode.json.
import { spawn } from "node:child_process"
import { resolve } from "node:path"

const SEARCHES = { shell: "Bash", grep: "Grep" }
const LIMIT = 5000

/** What `scia hint` prints, or nothing when it fails, is late or is not there. */
function hint(input, directory) {
  return new Promise((done) => {
    const env = { ...process.env, CLAUDE_PROJECT_DIR: directory }
    const scia = spawn("scia", ["hint"], { env, stdio: ["pipe", "pipe", "ignore"] })
    let said = ""
    const end = (text) => {
      clearTimeout(late)
      done(text)
    }
    // Not the `timeout` of spawn: "close" also waits for whatever scia has started.
    const late = setTimeout(() => {
      scia.kill()
      scia.stdout.destroy()
      end("")
    }, LIMIT)
    scia.stdout.on("data", (part) => (said += part))
    scia.stdin.on("error", () => {})
    scia.on("error", () => end(""))
    scia.on("close", (code) => end(code === 0 ? said : ""))
    scia.stdin.end(JSON.stringify(input))
  })
}

async function remind(event, directory) {
  const tool = event.tool.replace(/^scia_/, "mcp__scia__")
  const asked = tool !== event.tool
  // The program of `execute` gets the output of a search without what is added here.
  const known = asked ? tool : !event.codemode && SEARCHES[tool]
  if (!known || event.status !== "completed") return
  const content = event.result.content ?? []
  const said = await hint(
    {
      session_id: event.sessionID,
      cwd: resolve(directory, event.input?.workdir ?? "."),
      hook_event_name: "PostToolUse",
      tool_name: known,
      tool_input: { output_mode: "content", ...event.input },
      tool_response: content.map((part) => part.text ?? ""),
    },
    directory,
  )
  if (!said) return
  const text = `<system-reminder>${JSON.parse(said).hookSpecificOutput.additionalContext}</system-reminder>`
  event.result = { ...event.result, content: [...content, { type: "text", text }] }
}

export default {
  id: "scia-hint",
  async setup(ctx) {
    const directory = ctx.location.directory
    await ctx.tool.hook("execute.after", async (event) => {
      try {
        await remind(event, directory)
      } catch {
        // An error here would take the place of what the tool has answered.
      }
    })
  },
}
