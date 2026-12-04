import { logs, metrics, SeverityNumber, trace, type Counter, type Histogram, type Tracer } from "@opentelemetry/api";
import { OTLPLogExporter } from "@opentelemetry/exporter-logs-otlp-http";
import { OTLPMetricExporter } from "@opentelemetry/exporter-metrics-otlp-http";
import { OTLPTraceExporter } from "@opentelemetry/exporter-trace-otlp-http";
import { resourceFromAttributes } from "@opentelemetry/resources";
import { BatchLogRecordProcessor, ConsoleLogRecordExporter, SimpleLogRecordProcessor } from "@opentelemetry/sdk-logs";
import { PeriodicExportingMetricReader } from "@opentelemetry/sdk-metrics";
import { NodeSDK } from "@opentelemetry/sdk-node";
import { ATTR_SERVICE_NAME } from "@opentelemetry/semantic-conventions";
import type { BotConfig, InferenceMode } from "./config.js";

export interface AnswerAnalyticsEvent {
  status: "ok" | "error";
  inferenceMode: InferenceMode;
  modelId: string;
  guildId?: string;
  channelId: string;
  channelType: string;
  userId: string;
  messageId: string;
  questionChars: number;
  replyChars: number;
  inputTokens: number;
  outputTokens: number;
  totalTokens: number;
  toolCalls: number;
  toolNames: string[];
  stepCount: number;
  durationMs: number;
  errorType?: string;
}

interface BotMetrics {
  requests: Counter;
  durationMs: Histogram;
  tokens: Counter;
  toolCalls: Counter;
  releaseStatusRefreshes: Counter;
  releaseStatusUpdates: Counter;
}

let sdk: NodeSDK | undefined;
let botMetrics: BotMetrics | undefined;
let consoleDebug = false;

function resolveSignalUrl(base: string | undefined, explicit: string | undefined, suffix: string): string | undefined {
  if (explicit) return explicit;
  if (!base) return undefined;
  const trimmed = base.replace(/\/+$/, "");
  if (trimmed.endsWith(suffix)) return trimmed;
  return `${trimmed}${suffix}`;
}

export function startTelemetry(config: BotConfig): void {
  consoleDebug = config.otelConsoleDebug;

  const tracesUrl = resolveSignalUrl(config.otelEndpoint, config.otelTracesEndpoint, "/v1/traces");
  const metricsUrl = resolveSignalUrl(config.otelEndpoint, config.otelMetricsEndpoint, "/v1/metrics");
  const logsUrl = resolveSignalUrl(config.otelEndpoint, config.otelLogsEndpoint, "/v1/logs");

  const resource = resourceFromAttributes({
    [ATTR_SERVICE_NAME]: config.otelServiceName,
    "deployment.environment.name": config.nodeEnv,
    "ardia.inference_mode": config.inferenceMode,
    "ardia.model": config.modelId,
  });

  const headers = Object.keys(config.otelHeaders).length > 0 ? config.otelHeaders : undefined;

  const traceExporter = tracesUrl
    ? new OTLPTraceExporter({ url: tracesUrl, headers })
    : undefined;

  const metricReader = metricsUrl
    ? new PeriodicExportingMetricReader({
        exporter: new OTLPMetricExporter({ url: metricsUrl, headers }),
        exportIntervalMillis: 15_000,
      })
    : undefined;

  const logRecordProcessors = [];
  if (logsUrl) {
    logRecordProcessors.push(
      new BatchLogRecordProcessor({ exporter: new OTLPLogExporter({ url: logsUrl, headers }) }),
    );
  }
  if (config.otelConsoleDebug) {
    logRecordProcessors.push(
      new SimpleLogRecordProcessor({ exporter: new ConsoleLogRecordExporter() }),
    );
  }

  sdk = new NodeSDK({
    resource,
    traceExporter,
    metricReaders: metricReader ? [metricReader] : undefined,
    logRecordProcessors,
  });

  sdk.start();

  const meter = metrics.getMeter(config.otelServiceName);
  botMetrics = {
    requests: meter.createCounter("ardia.bot.requests.total", {
      description: "Total Discord support requests handled by the bot",
    }),
    durationMs: meter.createHistogram("ardia.bot.request.duration_ms", {
      description: "End-to-end duration of Discord support replies in milliseconds",
      unit: "ms",
    }),
    tokens: meter.createCounter("ardia.bot.tokens.total", {
      description: "Total LLM tokens consumed by the bot",
    }),
    toolCalls: meter.createCounter("ardia.bot.tool_calls.total", {
      description: "Total bot lookup tool invocations",
    }),
    releaseStatusRefreshes: meter.createCounter("ardia.bot.release_status.refreshes.total", {
      description: "Total release status tracker refreshes by status",
    }),
    releaseStatusUpdates: meter.createCounter("ardia.bot.release_status.updates.total", {
      description: "Total Discord release status embed updates by action and status",
    }),
  };
}

export async function shutdownTelemetry(): Promise<void> {
  if (!sdk) return;
  const active = sdk;
  sdk = undefined;
  await active.shutdown();
}

export function getBotTracer(serviceName = "ardia-discord-bot"): Tracer {
  return trace.getTracer(serviceName);
}

export function recordToolCall(toolName: string, status: "ok" | "error", durationMs: number): void {
  botMetrics?.toolCalls.add(1, {
    tool: toolName,
    status,
  });
  if (consoleDebug) {
    console.log(JSON.stringify({ event: "bot_tool_call", tool: toolName, status, durationMs }));
  }
}

export function recordReleaseStatusRefresh(status: "ok" | "error"): void {
  botMetrics?.releaseStatusRefreshes.add(1, { status });
  if (consoleDebug) {
    console.log(JSON.stringify({ event: "bot_release_status_refresh", status }));
  }
}

export function recordReleaseStatusUpdate(action: "created" | "edited", status: "ok" | "error"): void {
  botMetrics?.releaseStatusUpdates.add(1, { action, status });
  if (consoleDebug) {
    console.log(JSON.stringify({ event: "bot_release_status_update", action, status }));
  }
}

export function recordAnswerAnalytics(event: AnswerAnalyticsEvent): void {
  const commonAttrs = {
    status: event.status,
    mode: event.inferenceMode,
    model: event.modelId,
    channel_type: event.channelType,
  };

  botMetrics?.requests.add(1, commonAttrs);
  botMetrics?.durationMs.record(event.durationMs, commonAttrs);

  if (event.inputTokens > 0) {
    botMetrics?.tokens.add(event.inputTokens, { type: "input", model: event.modelId });
  }
  if (event.outputTokens > 0) {
    botMetrics?.tokens.add(event.outputTokens, { type: "output", model: event.modelId });
  }

  const logger = logs.getLogger("ardia-discord-bot");
  logger.emit({
    severityNumber: event.status === "ok" ? SeverityNumber.INFO : SeverityNumber.ERROR,
    severityText: event.status === "ok" ? "INFO" : "ERROR",
    body: event.status === "ok" ? "bot_question_answered" : "bot_question_failed",
    attributes: {
      event: event.status === "ok" ? "bot_question_answered" : "bot_question_failed",
      timestamp: new Date().toISOString(),
      status: event.status,
      inference_mode: event.inferenceMode,
      model: event.modelId,
      guild_id: event.guildId || "dm",
      channel_id: event.channelId,
      channel_type: event.channelType,
      user_id: event.userId,
      message_id: event.messageId,
      question_chars: event.questionChars,
      reply_chars: event.replyChars,
      input_tokens: event.inputTokens,
      output_tokens: event.outputTokens,
      total_tokens: event.totalTokens,
      tool_calls: event.toolCalls,
      tool_names: event.toolNames.join(","),
      step_count: event.stepCount,
      duration_ms: event.durationMs,
      ...(event.errorType ? { error_type: event.errorType } : {}),
    },
  });
}
