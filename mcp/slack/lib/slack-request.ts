import { AsyncLocalStorage } from "node:async_hooks";

// All Slack dispatches and retry waits in one tool call share its cancellation.
export const slackRequestSignal = new AsyncLocalStorage<AbortSignal>();
