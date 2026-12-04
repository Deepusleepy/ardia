import { createServer } from "node:http";
import { Events } from "discord.js";
import { SupportAssistant, SYSTEM_PROMPT } from "./assistant.js";
import { loadConfig } from "./config.js";
import { createDiscordBot } from "./discord.js";
import { createBotModel } from "./model.js";
import { RepositoryCache } from "./repository.js";
import { createReleaseStatusTracker } from "./releaseStatus.js";
import { shutdownTelemetry, startTelemetry } from "./telemetry.js";

async function main(): Promise<void> {
  const config = loadConfig();

  if (!config.discordBotToken) {
    throw new Error("DISCORD_BOT_TOKEN is required to start the Discord bot");
  }

  startTelemetry(config);

  const model = createBotModel(config, SYSTEM_PROMPT);
  const repository = new RepositoryCache();
  const assistant = new SupportAssistant(config, model, repository);
  const client = createDiscordBot(config, assistant);
  const releaseStatus = createReleaseStatusTracker(client, config);
  client.once(Events.ClientReady, () => releaseStatus?.start());

  const healthPort = Number.parseInt(process.env.PORT || "", 10);
  const healthServer = Number.isFinite(healthPort) && healthPort > 0
    ? createServer((req, res) => {
        if (req.url === "/health" || req.url === "/") {
          res.writeHead(200, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ ok: true, ready: client.isReady(), model: config.modelId }));
          return;
        }
        res.writeHead(404);
        res.end();
      })
    : undefined;

  if (healthServer) {
    healthServer.listen(healthPort, "0.0.0.0");
  }

  let shuttingDown = false;
  const shutdown = async (signal: string) => {
    if (shuttingDown) return;
    shuttingDown = true;
    console.log(`Shutting down (${signal})...`);
    healthServer?.close();
    releaseStatus?.stop();
    client.destroy();
    await repository.close().catch(() => undefined);
    await shutdownTelemetry().catch(() => undefined);
    process.exit(0);
  };

  process.on("SIGINT", () => void shutdown("SIGINT"));
  process.on("SIGTERM", () => void shutdown("SIGTERM"));

  await client.login(config.discordBotToken);
  if (!shuttingDown) void repository.warm();
}

main().catch(async (error) => {
  console.error(error);
  await shutdownTelemetry().catch(() => undefined);
  process.exit(1);
});
