export type InferenceMode = "vibeproxy" | "codex";

export interface BotConfig {
  nodeEnv: string;
  discordBotToken: string;
  releaseChannelId: string;
  releaseStatusEnabled: boolean;
  githubToken?: string;
  inferenceMode: InferenceMode;
  modelId: string;
  vibeproxyBaseUrl: string;
  vibeproxyApiKey: string;
  codexBaseUrl: string;
  codexAuthJson?: string;
  codexAuthFile?: string;
  codexToken?: string;
  codexRefreshToken?: string;
  codexAccountId?: string;
  otelServiceName: string;
  otelEndpoint?: string;
  otelTracesEndpoint?: string;
  otelMetricsEndpoint?: string;
  otelLogsEndpoint?: string;
  otelHeaders: Record<string, string>;
  otelConsoleDebug: boolean;
  maxToolSteps: number;
  maxContextMessages: number;
}

function parseOtelHeaders(raw: string | undefined, ingestKey: string | undefined): Record<string, string> {
  const headers: Record<string, string> = {};
  if (raw) {
    for (const entry of raw.split(",")) {
      const idx = entry.indexOf("=");
      if (idx <= 0) continue;
      const key = entry.slice(0, idx).trim();
      const value = entry.slice(idx + 1).trim();
      if (key && value) {
        headers[key] = decodeURIComponent(value);
      }
    }
  }
  if (ingestKey && !headers["x-ardia-ingest"]) {
    headers["x-ardia-ingest"] = ingestKey;
  }
  return headers;
}

function parsePositiveInt(raw: string | undefined, fallback: number): number {
  if (!raw) return fallback;
  const parsed = Number.parseInt(raw, 10);
  return Number.isFinite(parsed) && parsed > 0 ? parsed : fallback;
}

function resolveInferenceMode(env: NodeJS.ProcessEnv, nodeEnv: string): InferenceMode {
  const explicit = env.INFERENCE_MODE?.trim().toLowerCase();
  if (explicit === "vibeproxy" || explicit === "codex") {
    return explicit;
  }
  return nodeEnv === "production" ? "codex" : "vibeproxy";
}

export function loadConfig(env: NodeJS.ProcessEnv = process.env): BotConfig {
  const nodeEnv = env.NODE_ENV?.trim() || "development";
  const inferenceMode = resolveInferenceMode(env, nodeEnv);
  const collectorHost = env.COLLECTOR_HOST?.trim() || undefined;
  const otelLogsEndpoint =
    env.OTEL_EXPORTER_OTLP_LOGS_ENDPOINT?.trim() ||
    (collectorHost ? `http://${collectorHost}:4318/v1/logs` : undefined);
  const releaseStatusFlag = env.RELEASE_STATUS_ENABLED?.trim().toLowerCase();

  return {
    nodeEnv,
    discordBotToken: env.DISCORD_BOT_TOKEN?.trim() || "",
    releaseChannelId: env.RELEASE_CHANNEL_ID?.trim() ?? "1577688638186065930",
    releaseStatusEnabled: releaseStatusFlag !== "false" && releaseStatusFlag !== "0",
    githubToken: env.GITHUB_TOKEN?.trim() || undefined,
    inferenceMode,
    modelId: env.MODEL_ID?.trim() || "gpt-6-luna",
    vibeproxyBaseUrl: (env.VIBEPROXY_BASE_URL?.trim() || "http://localhost:8317/v1").replace(/\/+$/, ""),
    vibeproxyApiKey: env.VIBEPROXY_API_KEY?.trim() || "vibeproxy",
    codexBaseUrl: (env.CODEX_BASE_URL?.trim() || "https://chatgpt.com/backend-api/codex").replace(/\/+$/, ""),
    codexAuthJson: env.CODEX_AUTH_JSON?.trim() || undefined,
    codexAuthFile: env.CODEX_AUTH_FILE?.trim() || undefined,
    codexToken: env.CODEX_TOKEN?.trim() || env.CODEX_ACCESS_TOKEN?.trim() || undefined,
    codexRefreshToken: env.CODEX_REFRESH_TOKEN?.trim() || undefined,
    codexAccountId: env.CODEX_ACCOUNT_ID?.trim() || undefined,
    otelServiceName: env.OTEL_SERVICE_NAME?.trim() || "ardia-discord-bot",
    otelEndpoint: env.OTEL_EXPORTER_OTLP_ENDPOINT?.trim() || undefined,
    otelTracesEndpoint: env.OTEL_EXPORTER_OTLP_TRACES_ENDPOINT?.trim() || undefined,
    otelMetricsEndpoint: env.OTEL_EXPORTER_OTLP_METRICS_ENDPOINT?.trim() || undefined,
    otelLogsEndpoint,
    otelHeaders: parseOtelHeaders(env.OTEL_EXPORTER_OTLP_HEADERS, env.ARDIA_INGEST_KEY?.trim()),
    otelConsoleDebug: env.OTEL_CONSOLE_DEBUG === "1" || env.OTEL_CONSOLE_DEBUG === "true",
    maxToolSteps: parsePositiveInt(env.MAX_TOOL_STEPS, 6),
    maxContextMessages: parsePositiveInt(env.MAX_CONTEXT_MESSAGES, 8),
  };
}
