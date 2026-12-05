import { Client } from "discord.js"
import { z } from "zod"
import {
  createCategoryHandler,
  createForumChannelHandler,
  createTextChannelHandler,
  createVoiceChannelHandler,
  deleteCategoryHandler,
  deleteChannelHandler,
  editCategoryHandler,
  editChannelHandler,
  readMessagesHandler,
  removeChannelPermissionsHandler,
  setChannelPermissionsHandler,
} from "./channel.js"
import {
  createForumPostHandler,
  deleteForumPostHandler,
  getForumChannelsHandler,
  getForumPostHandler,
  getForumTagsHandler,
  listForumThreadsHandler,
  replyToForumHandler,
  setForumTagsHandler,
  updateForumPostHandler,
} from "./forum.js"
import { loginHandler } from "./login.js"
import {
  addMultipleReactionsHandler,
  addReactionHandler,
  deleteMessageHandler,
  getReactionUsersHandler,
  removeReactionHandler,
} from "./reactions.js"
import {
  assignRoleHandler,
  createRoleHandler,
  deleteRoleHandler,
  editRoleHandler,
  getMemberHandler,
  listMembersHandler,
  listRolesHandler,
  removeRoleHandler,
} from "./roles.js"
import { editMessageHandler, sendMessageHandler } from "./send-message.js"
import {
  getServerInfoHandler,
  listServersHandler,
  searchMessagesHandler,
} from "./server.js"
import { ToolContext, ToolHandler, ToolResponse } from "./types.js"
import {
  createWebhookHandler,
  deleteWebhookHandler,
  editWebhookHandler,
  sendWebhookMessageHandler,
} from "./webhooks.js"

// Export tool handlers
export {
  loginHandler,
  sendMessageHandler,
  getForumChannelsHandler,
  createForumPostHandler,
  getForumPostHandler,
  listForumThreadsHandler,
  replyToForumHandler,
  deleteForumPostHandler,
  getForumTagsHandler,
  setForumTagsHandler,
  updateForumPostHandler,
  editMessageHandler,
  createTextChannelHandler,
  createForumChannelHandler,
  editChannelHandler,
  deleteChannelHandler,
  readMessagesHandler,
  getServerInfoHandler,
  addReactionHandler,
  addMultipleReactionsHandler,
  removeReactionHandler,
  getReactionUsersHandler,
  deleteMessageHandler,
  createWebhookHandler,
  sendWebhookMessageHandler,
  editWebhookHandler,
  deleteWebhookHandler,
  createCategoryHandler,
  editCategoryHandler,
  deleteCategoryHandler,
  createVoiceChannelHandler,
  setChannelPermissionsHandler,
  removeChannelPermissionsHandler,
  listRolesHandler,
  createRoleHandler,
  editRoleHandler,
  deleteRoleHandler,
  assignRoleHandler,
  removeRoleHandler,
  listMembersHandler,
  getMemberHandler,
  listServersHandler,
  searchMessagesHandler,
}

// Jiyuu: keep this `export type`. Bun transpiles each file on its own and
// cannot tell these are interfaces, so a plain `export { ... }` fails at
// startup with "export 'ToolContext' not found". tsc erased it upstream.
export type { ToolResponse, ToolContext, ToolHandler }

// Create tool context
export function createToolContext(client: Client): ToolContext {
  return { client }
}
