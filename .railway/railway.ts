// Railway Infrastructure as Code for Warden.
// Usage: `railway config plan` then `railway config apply` (see README).
// Secrets are never written here: they are set with `railway variables --set`
// and kept with preserve().
import { defineRailway, postgres, preserve, project, service } from "railway/iac";

export default defineRailway(() => {
  const db = postgres("postgres");

  const warden = service("warden", {
    // The repository is connected from the dashboard (Settings → Source) so no
    // GitHub owner/name is stored in the repo. The root Dockerfile is used automatically.
    healthcheck: "/health",
    healthcheckTimeout: 120,
    // Long polling: exactly one instance may run, otherwise Telegram returns 409.
    replicas: 1,
    env: {
      DATABASE_URL: db.env.DATABASE_URL,
      BOT_TOKEN: preserve(),
      QWEN_KEYS: preserve(),
      QWEN_BASE_URL: preserve(),
      GROUP_CHAT_ID: preserve(),
      OWNER_ID: preserve(),
      SUDO_IDS: preserve(),
      RUST_LOG: "warden=info,warn",
      // Avoid two pollers during a redeploy (see README, "needs confirmation").
      RAILWAY_DEPLOYMENT_OVERLAP_SECONDS: "0",
    },
  });

  return project("warden", { resources: [warden, db] });
});
