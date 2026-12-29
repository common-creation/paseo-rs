  const paseoDirectToolNames = [];
  const paseoDeferredToolNames = [];

  function formatPaseoBridgeError(payload, status) {
    const detail = Array.isArray(payload?.issues)
      ? payload.issues
          .map((issue) => {
            const issuePath =
              Array.isArray(issue?.path) && issue.path.length > 0 ? issue.path.join(".") : "input";
            return issuePath + ": " + (issue?.message ?? "Invalid value");
          })
          .join("; ")
      : "";
    const message =
      typeof payload?.error === "string" && payload.error.length > 0
        ? payload.error
        : "Paseo tool bridge failed: " + status;
    return detail ? message + ": " + detail : message;
  }

  function normalizePaseoToolContent(content, structuredContent, toolName, isError) {
    const items = [];
    if (Array.isArray(content)) {
      for (const part of content) {
        if (!part || typeof part !== "object") {
          continue;
        }
        if (part.type === "text" && typeof part.text === "string") {
          items.push({ type: "text", text: part.text });
        } else if (
          part.type === "image" &&
          typeof part.data === "string" &&
          typeof part.mimeType === "string"
        ) {
          items.push({ type: "image", data: part.data, mimeType: part.mimeType });
        } else {
          items.push({ type: "text", text: JSON.stringify(part) });
        }
      }
    }
    if (items.length === 0 && structuredContent !== undefined) {
      items.push({ type: "text", text: JSON.stringify(structuredContent) });
    }
    if (items.length === 0 && isError) {
      items.push({ type: "text", text: "Paseo tool " + toolName + " returned an error" });
    }
    return items;
  }

  function parsePaseoBridgeSuccessPayload(payload, toolName) {
    if (!payload || typeof payload !== "object" || Array.isArray(payload)) {
      throw new Error("Malformed response from Paseo tool bridge for tool " + toolName);
    }
    if (!Array.isArray(payload.content)) {
      throw new Error("Missing content array from Paseo tool bridge for tool " + toolName);
    }
    return payload;
  }

  if (typeof pi.registerTool === "function") {
    for (const tool of paseoToolsConfig.tools) {
      if (tool.exposure === "direct") {
        paseoDirectToolNames.push(tool.name);
      } else {
        paseoDeferredToolNames.push(tool.name);
      }
      pi.registerTool({
        name: tool.name,
        label: tool.label,
        description: tool.description,
        parameters: tool.parameters,
        outputSchema: tool.outputSchema,
        exposure: tool.exposure,
        ...(tool.exposure === "deferred" ? { namespace: paseoToolsConfig.namespace } : {}),
        async execute(_toolCallId, params, signal) {
          const response = await fetch(
            paseoToolsConfig.baseUrl + "/tools/" + encodeURIComponent(tool.name),
            {
              method: "POST",
              headers: {
                Authorization: "Bearer " + paseoToolsConfig.token,
                "Content-Type": "application/json",
              },
              body: JSON.stringify(params ?? {}),
              signal,
            },
          );
          if (!response.ok) {
            const errorPayload = await response.json().catch(() => null);
            throw new Error(formatPaseoBridgeError(errorPayload, response.status));
          }
          let rawPayload;
          try {
            rawPayload = await response.json();
          } catch {
            throw new Error("Invalid JSON response from Paseo tool bridge for tool " + tool.name);
          }
          const payload = parsePaseoBridgeSuccessPayload(rawPayload, tool.name);
          const isError = payload.isError === true;
          const content = normalizePaseoToolContent(
            payload.content,
            payload.structuredContent,
            tool.name,
            isError,
          );
          return {
            content,
            details: { server: "paseo", tool: tool.name },
            // Pi codemode's toScriptValue() checks tool.outputSchema && structuredContent !== undefined
            // before isError, so omit structuredContent on error results so failed calls reject cleanly.
            ...(!isError && payload.structuredContent !== undefined
              ? { structuredContent: payload.structuredContent }
              : {}),
            ...(isError ? { isError: true } : {}),
          };
        },
      });
    }
  }

  function ensurePaseoToolsReachable() {
    if (
      typeof pi.getAllTools !== "function" ||
      typeof pi.getActiveTools !== "function" ||
      typeof pi.setActiveTools !== "function"
    ) {
      return;
    }
    const active = pi.getActiveTools();
    const toActivate = [];
    for (const name of paseoDirectToolNames) {
      if (!active.includes(name)) {
        toActivate.push(name);
      }
    }
    if (paseoDeferredToolNames.length > 0) {
      const allTools = pi.getAllTools();
      const hasReachingTool = (name) =>
        allTools.some((tool) => tool.name === name && typeof tool.reachesTools === "function");
      if (hasReachingTool("tool_search")) {
        if (!active.includes("tool_search")) {
          toActivate.push("tool_search");
        }
      } else if (hasReachingTool("codemode")) {
        if (!active.includes("codemode")) {
          toActivate.push("codemode");
        }
      } else {
        for (const name of paseoDeferredToolNames) {
          if (!active.includes(name)) {
            toActivate.push(name);
          }
        }
      }
    }
    if (toActivate.length > 0) {
      pi.setActiveTools([...active, ...toActivate]);
    }
  }

  pi.on("session_start", async () => {
    ensurePaseoToolsReachable();
  });

  if (paseoDeferredToolNames.length > 0) {
    pi.on("before_agent_start", async (event) => {
      const sections = event.systemPromptOptions?.sections;
      if (!sections || typeof pi.getActiveTools !== "function") {
        return undefined;
      }
      const active = pi.getActiveTools();
      if (active.includes("tool_search")) {
        sections.paseo_tools =
          "Paseo host tools (namespace `" +
          paseoToolsConfig.namespace.name +
          "`: " +
          paseoToolsConfig.namespace.description +
          ") are available on demand via `tool_search`.";
      } else {
        delete sections.paseo_tools;
      }
      return undefined;
    });
  }
