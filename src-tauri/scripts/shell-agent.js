// Agent API for app-ly — window.shell.agent.
//
// Pattern 1: app-ly hosts real agent harnesses (Claude Code, Codex, ...)
// through the agent-manager crate. This file is the JS face of it:
//
//   - harness registry: config entries plus ones the app registers at runtime
//   - tool/resource registration: definitions live in Rust, handler
//     functions stay here and are invoked when a hosted harness (Pattern 1)
//     or an external MCP client (Pattern 2, [mcp.security] allowAppTools)
//     calls them. window.shell.tools is the same registry under its own
//     name; shell.agent.registerTool/unregisterTool/listTools are aliases.
//   - sessions: start a harness, send prompts, cancel turns, answer
//     permission requests, follow the event stream
//
// Events arrive on two channels:
//
//   shell://agent-event      { sessionId, event: { type, ... } }
//   shell://agent-tool-call  { requestId, kind, name?, uri?, arguments? }
//
// Session events mimic ACP's session/update vocabulary (camelCase keys,
// snake_case discriminants) — the same shape agent-manager projects — with
// extra types: session_started, permission_request, turn_ended, log,
// session_ended, usage ({ used, size, cost, model, spend, subagent }),
// rate_limit and compacted.

(() => {
  "use strict";

  const invoke = (command, payload) =>
    window.__TAURI__.core.invoke(command, payload);

  // Handler functions live only here; Rust holds the definitions.
  const agentTools = new Map(); // tool name -> handler
  const agentResources = new Map(); // resource uri -> handler
  let listeners = null;
  const updateCallbacks = new Set();

  // This window's label: tool calls are emitted to the registering window
  // only, session events to the starting window plus built-in chat
  // windows, and
  // both listeners take only events targeted at this window.
  const currentLabel = () =>
    window.__TAURI__.webviewWindow.getCurrentWebviewWindow().label;

  // The two event listeners are registered once, lazily. Registration is
  // awaited before the first start, so no tool call and no session event
  // can arrive before a listener exists.
  const ready = () => {
    if (!listeners) {
      listeners = Promise.all([
        window.__TAURI__.event.listen(
          "shell://agent-tool-call",
          (event) => toolCall(event.payload),
          { target: { kind: "WebviewWindow", label: currentLabel() } },
        ),
        window.__TAURI__.event.listen(
          "shell://agent-event",
          (event) => sessionEvent(event.payload),
          { target: { kind: "WebviewWindow", label: currentLabel() } },
        ),
      ]).catch((error) => {
        listeners = null; // let the next call retry
        throw error;
      });
    }
    return listeners;
  };

  // A harness called a JS tool or resource. Dispatch to the handler and
  // post the answer back; a handler that throws posts the error message.
  // A call for a name this window did not register is not ours: it gets no
  // answer at all, so it can never race the owning window's real one.
  const toolCall = async (payload) => {
    const requestId = payload.requestId;
    const handler =
      payload.kind === "resource"
        ? agentResources.get(payload.uri)
        : agentTools.get(payload.name);
    if (!handler) return;
    try {
      const result =
        payload.kind === "resource"
          ? await handler(payload)
          : await handler(payload.arguments ?? {});
      await invoke("shell_agent_tool_result", { requestId, result: result ?? null });
    } catch (error) {
      await invoke("shell_agent_tool_result", {
        requestId,
        error: (error && error.message) || String(error),
      });
    }
  };

  // Fan a session event out to every onUpdate callback.
  const sessionEvent = (payload) => {
    updateCallbacks.forEach((callback) => {
      try {
        callback(payload);
      } catch (error) {
        console.error("shell.agent onUpdate callback error:", error);
      }
    });
  };

  // ── Tool registry (window.shell.tools, aliased on shell.agent) ──────

  // Register a tool. The handler stays in JS:
  //   register({ name, description?, inputSchema?, handler })
  // Needs an [agent] or [mcp] table. Names of built-in app-ly MCP tools
  // are refused, and so is a name another open window registered.
  const registerTool = async (definition) => {
    if (!definition || !definition.name) {
      throw new Error("tool must have a name");
    }
    if (typeof definition.handler !== "function") {
      throw new Error("tool must have a handler function");
    }
    // Calls arrive as events: the listener must exist before any can.
    await ready();
    const previous = agentTools.get(definition.name);
    agentTools.set(definition.name, definition.handler);
    return invoke("shell_agent_register_tool", { tool: {
      name: definition.name,
      description: definition.description ?? "",
      inputSchema: definition.inputSchema ?? {
        type: "object",
        properties: {},
      },
    } }).catch((error) => {
      // Roll back so JS and Rust never disagree about what exists.
      if (previous) agentTools.set(definition.name, previous);
      else agentTools.delete(definition.name);
      throw error;
    });
  };

  const unregisterTool = (name) => {
    agentTools.delete(name);
    return invoke("shell_agent_unregister_tool", { name });
  };

  const listTools = () => invoke("shell_agent_list_tools");

  const tools = {
    register: registerTool,
    unregister: unregisterTool,
    list: listTools,
  };

  const agent = {
    // Whether agent hosting is on. Never rejects.
    isEnabled: () =>
      invoke("shell_agent_is_enabled").catch(() => false),

    // The effective [agent] configuration.
    config: () => invoke("shell_agent_config"),

    // One-time initialization: reports the harness registry and the
    // harness ids agent-manager supports.
    initialize: async () => {
      await ready();
      return invoke("shell_agent_initialize");
    },

    // ── Harness registry ──────────────────────────────────────────────

    // Register or replace a JS harness entry at runtime:
    //   setupHarness({ name, executable?, env?, nativeConfig? })
    // executable/env need [agent] allowJsHarnessConfig = true; a name (or
    // harness) configured in app.toml cannot be replaced. nativeConfig: true
    // from JS is ignored on isolated runs.
    setupHarness: (config) =>
      invoke("shell_agent_setup_harness", { config: {
        name: config.name,
        executable: config.executable ?? null,
        env: config.env ?? null,
        nativeConfig: config.nativeConfig ?? null,
      } }),

    // Remove a JS-registered harness (config entries stay).
    removeHarness: (name) => invoke("shell_agent_remove_harness", { name }),

    // The harness registry:
    // env values are redacted ("***"); permissionModes lists only the
    // modes start() accepts here.
    //   { harnesses: [{ name, executable, env, nativeConfig, source,
    //                   permissionModes: [{ id, label }], supportsIsolation,
    //                   steer, multiTurn, supportsAttachments,
    //                   inlineAttachments, supportsResume, liveConfig }],
    //     builtin: [{ id, permissionModes, supportsIsolation, steer,
    //                 multiTurn, supportsAttachments, inlineAttachments,
    //                 supportsResume, liveConfig }],
    //     supportsIsolation }
    // steer: a send() during a running turn joins that turn (else it
    // queues). multiTurn false: one turn per process (resume continues).
    // liveConfig: setConfigOption changes model / thinking / mode on the
    // running process; false (Claude Code's native bridge): stop, then
    // resume(id, { model, thinking, permissionMode }).
    listHarnesses: () => invoke("shell_agent_list_harnesses"),

    // Models a harness offers: [{ id, description, default }]. Runs the
    // harness CLI on first call (claude: a local `/model` probe, no tokens
    // billed but a login is needed), then cached for the app's lifetime.
    // Rejects when discovery fails; fall back to a free-text model.
    listModels: (name) => invoke("shell_agent_list_models", { harness: name }),

    // Thinking levels per model, in the harness's own vocabulary:
    //   { models: { <modelId>: { levels: [{ value, label, description }],
    //                            defaultLevel } } }
    // An empty map / empty levels: no thinking knob. Cached like listModels.
    listThinking: (name) =>
      invoke("shell_agent_list_thinking", { harness: name }),

    // ── Tools (exposed to the harness over MCP) ────────────────────────
    // Aliases of window.shell.tools (one registry for both patterns).

    registerTool: (definition) => registerTool(definition),
    unregisterTool: (name) => unregisterTool(name),
    listTools: () => listTools(),

    // ── Resources (read through the harness's app_read_resource tool) ──

    //   registerResource({ uri, name?, description?, mimeType?, handler })
    registerResource: async (definition) => {
      if (!definition || !definition.uri) {
        throw new Error("resource must have a uri");
      }
      if (typeof definition.handler !== "function") {
        throw new Error("resource must have a handler function");
      }
      // Calls arrive as events: the listener must exist before any can.
      await ready();
      const previous = agentResources.get(definition.uri);
      agentResources.set(definition.uri, definition.handler);
      return invoke("shell_agent_register_resource", { resource: {
        uri: definition.uri,
        name: definition.name ?? definition.uri,
        description: definition.description ?? "",
        mimeType: definition.mimeType ?? "application/json",
      } }).catch((error) => {
        // Roll back so JS and Rust never disagree about what exists.
        if (previous) agentResources.set(definition.uri, previous);
        else agentResources.delete(definition.uri);
        throw error;
      });
    },

    unregisterResource: (uri) => {
      agentResources.delete(uri);
      return invoke("shell_agent_unregister_resource", { uri });
    },

    listResources: () => invoke("shell_agent_list_resources"),

    // ── Sessions ────────────────────────────────────────────────────────

    // Start a harness session:
    //   start({ harness, model?, instructions?, isolate?, permissionMode? })
    //     -> { sessionId, harness, name, model, startedAt, permissionMode, isolate }
    // isolate: true (config profile, else the base profile), false (none),
    // or a profile name; absent = [agent] isolate. A configured isolate is a
    // floor: false or another profile is ignored (logged) unless
    // [agent] allowJsIsolationOverride = true.
    // permissionMode: one of the harness's listHarnesses() permissionModes
    // ids; an unsupported mode is ignored (logged). Without
    // [agent] allowedPermissionModes only reviewed, attended modes are
    // accepted (claude: default/acceptEdits/manual/plan; codex:
    // read-only/workspace-write); anything else is refused.
    // The session belongs to this window: only it and the built-in chat
    // window can stop/send/cancel/answerPermission, list it, or receive
    // its events. A custom openWindow window is an ordinary app window.
    // thinking: a level value from listThinking() (short token; validated).
    start: async (options = {}) => {
      await ready();
      return invoke("shell_agent_start", { request: {
        harness: options.harness,
        model: options.model ?? null,
        instructions: options.instructions ?? null,
        isolate: options.isolate ?? null,
        permissionMode: options.permissionMode ?? null,
        thinking: options.thinking ?? null,
      } });
    },

    stop: (sessionId) => invoke("shell_agent_stop", { sessionId }),

    listSessions: () => invoke("shell_agent_list_sessions"),

    // Send one prompt turn:
    //   send(id, "text") or send(id, { text, files: [{ name, mime, data }] })
    // data is base64 (no data: prefix). At most 10 files / 10 MB decoded.
    // Files are saved under the harness's working dir
    // (attachments/<sessionId>/<name>) and the text gets a note naming
    // them; with inlineAttachments, images are also sent inline.
    send: (sessionId, message) => {
      const isText = typeof message === "string";
      const text = isText ? message : (message && message.text) ?? "";
      const files = isText ? [] : (message && message.files) || [];
      return invoke("shell_agent_send", {
        sessionId,
        text,
        files: files.map((file) => ({
          name: String(file.name ?? "file"),
          mime: file.mime ?? file.type ?? null,
          data: file.data,
        })),
      });
    },

    // Change a harness-advertised option on a live session (ids from a
    // session_update config_option_update: "model", "mode", "thinking", ...).
    // value: string (select) or boolean. Rejects where the harness cannot
    // change it mid-session (Claude Code's native bridge; see liveConfig).
    // A model / thinking / mode change is recorded, so resume() keeps it.
    setConfigOption: (sessionId, configId, value) =>
      invoke("shell_agent_set_config_option", { sessionId, configId, value }),

    // ── Stored sessions ─────────────────────────────────────────────────
    // Every session is recorded under dataPath/agent/sessions/<sessionId>.
    // Built-in chat windows see all of them; other windows only their own.

    // [{ sessionId, title, harness, name, model, thinking, isolate,
    //    permissionMode, nativeConfig, harnessSessionId, owner,
    //    createdAt, updatedAt (epoch ms), live,
    //    usage: { input, output, thinking, cacheRead, cacheWrite, cost,
    //             currency, used, size } }], most recently updated first.
    history: () => invoke("shell_agent_list_history"),

    // The stored events as [{ sessionId, event }] — the same envelopes
    // onUpdate delivers, so a transcript replays through one code path.
    transcript: (sessionId) =>
      invoke("shell_agent_read_transcript", { sessionId }),

    // Continue a stored session under the same sessionId (new process,
    // harness resume). -> session info as start(), with resumed: true.
    // overrides (optional): { model?, thinking?, permissionMode? } replace
    // the stored values for this run and are recorded (null/absent = keep,
    // "" = harness default). Checked like start(): the permission mode
    // against [agent] allowedPermissionModes, thinking as a level token.
    // Isolation cannot be overridden.
    resume: async (sessionId, overrides) => {
      await ready();
      return invoke("shell_agent_resume", { sessionId, overrides: overrides ?? null });
    },

    // Stop it when live, then delete its stored data. -> boolean (existed).
    deleteSession: (sessionId) => invoke("shell_agent_delete", { sessionId }),

    // Cancel the turn in flight; the session survives.
    cancel: (sessionId) => invoke("shell_agent_cancel", { sessionId }),

    // Answer a permission_request event. optionId selects one of the
    // offered options; omitting it cancels the request.
    answerPermission: (sessionId, requestId, optionId, updatedInput) =>
      invoke("shell_agent_answer_permission", {
        sessionId,
        requestId,
        optionId: optionId ?? null,
        updatedInput: updatedInput ?? null,
      }),

    // ── Event stream ────────────────────────────────────────────────────

    // Subscribe to session events:
    //   onUpdate(({ sessionId, event }) => {...})
    // Returns an unsubscribe function. Subscribing installs the listeners,
    // so a page that only listens (a reattached chat window) gets events.
    onUpdate: (callback) => {
      if (typeof callback !== "function") {
        throw new Error("onUpdate requires a function callback");
      }
      updateCallbacks.add(callback);
      ready().catch((error) =>
        console.error("shell.agent: event listener setup failed:", error),
      );
      return () => updateCallbacks.delete(callback);
    },

    // ── Agent chat window ──────────────────────────────────────────────

    // Open the built-in agent chat window (embedded UI, harness picker,
    // settings panel). The menu item and Cmd/Ctrl+Shift+A shortcut call
    // the same command.
    openChat: () => invoke("shell_agent_chat_open"),
    // openWindow({ title?, width?, height?, url?, ... }) -> windowId
    // url: the built-in chat (default) or an app shell://localhost/ page;
    // other __app-ly__/ pages and non-shell URLs are refused. Only the
    // built-in chat gets cross-session privilege.
    // closeWindow only closes windows openWindow/openChat opened.
    openWindow: (config) => invoke("shell_agent_window_open", { config: config ?? {} }),
    closeWindow: (windowId) => invoke("shell_agent_window_close", { windowId }),
    listWindows: () => invoke("shell_agent_window_list"),
  };

  if (window.shell) {
    window.shell.agent = agent;
    window.shell.tools = tools;
  } else {
    console.warn("window.shell not found; agent API not exposed");
  }
})();
