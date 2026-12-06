import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

export function resultText(result: Pick<CallToolResult, "content">): string {
  const first = result.content[0];
  if (first?.type !== "text") throw new Error("Expected text tool content");
  return first.text;
}
