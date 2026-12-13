export const EDIT_AGE_ENV = "SLACK_MCP_EDIT_DELETE_MAX_AGE_HOURS";
export const EDIT_AGE_HEADER = "x-slack-mcp-edit-delete-max-age-hours";
export const DEFAULT_MAX_AGE_HOURS = 168;

export function parseEditAge(raw: string | null | undefined) {
  const hours = Number(raw);
  return Number.isFinite(hours) && hours > 0 ? hours : undefined;
}
