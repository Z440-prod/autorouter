// OpenCode 1.x MCP configuration.
export const AutoRouter = async () => ({
  config: async config => {
    config.mcp ??= {}
    config.mcp.autorouter ??= {
      type: "local",
      command: ["autorouter", "serve", "--target", "opencode"],
    }
  },
})
