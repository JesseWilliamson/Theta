# AI Assistant (Agent Client Protocol)

Theta can chat with a locally installed [ACP v1](https://agentclientprotocol.com/protocol/v1/overview) agent.
It doesn't install an agent, choose a model, or require an AI subscription of its own. Your chosen agent may
need its own sign-in, and its provider's billing and data-handling rules apply.

1. Install a trusted ACP-compatible agent and sign in using its own instructions.
2. Open the command palette and select **AI Assistant (ACP)…**.
3. Enter the absolute path to the executable, and any args as a JSON string array (for example,
   `["--acp"]` if that agent needs the flag). On Windows choose the agent's native `.exe`, not a batch shim.
   If your agent only ships a Windows command shim, choose its documented native launcher instead. For a Node-based agent,
   point Theta at an absolute `node.exe` path and pass the agent's absolute entry script as the first JSON argument.
   [Gemini CLI](https://geminicli.com/docs/cli/acp-mode/) uses the `--acp` flag.
4. Select **Start agent**, then ask a question. If you've selected SQL in the console, choose **Attach selected SQL**
   to review that exact selection before sending. Clear it with **Remove SQL**. No schema, credentials,
   rows, or editor contents are loaded into an agent automatically.
5. Use **Copy response** to take a suggestion back to the editor, or **Cancel reply** to stop the current turn.
   Theta never inserts or executes suggested SQL. Close the dialog or select **Disconnect** to end the session.

Theta starts the executable directly in an empty temporary working directory with a small set of ordinary
environment values (such as PATH and home directory), not the database/provider secrets from Theta's environment.
This is **not an operating-system sandbox**: the agent is local software running with your user permissions and
may still have access to your files and its own provider configuration. Only start software you trust and only
send data you are allowed to share. Theta doesn't save the chat to its own history; the agent may retain it.

The client supports a fresh ACP v1 session over stdio, streamed text and cancellation. It passes no MCP servers,
does not expose filesystem or terminal actions, and cancels incoming permission requests. Agent configurations
which require interactive ACP authentication, agent mode selection, image input or workspace tool permissions
are not supported. Configure authentication through the chosen agent before connecting.
