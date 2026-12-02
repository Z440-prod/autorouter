// OpenCode 1.x config and session hooks.
import { execFile } from "node:child_process"

export const AutoRouter = async ({ directory } = {}) => ({
  config: async config => {
    config.mcp ??= {}
    config.mcp.autorouter ??= {
      type: "local",
      command: ["autorouter", "serve", "--target", "opencode"],
    }
  },
  event: async ({ event }) => {
    if (!directory || event?.type !== "session.status") return
    const { sessionID, status } = event.properties
    if (!sessionID || !["idle", "busy", "retry"].includes(status?.type)) return
    await new Promise(resolve => {
      const child = execFile("autorouter", ["pulse-hook", "--host", "opencode"],
        { cwd: directory, timeout: 2000 }, () => resolve())
      child.stdin.on("error", () => {})
      child.stdin.end(JSON.stringify({
        session_id: sessionID, cwd: directory, hook_event_name: status.type,
      }))
    })
  },
})
