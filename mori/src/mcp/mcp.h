#ifndef CBM_MCP_H
#define CBM_MCP_H

/* The caller owns the server and frees each tool reply with free(). */
typedef struct cbm_mcp_server cbm_mcp_server_t;

cbm_mcp_server_t *cbm_mcp_server_new(const char *store_path);
void cbm_mcp_server_free(cbm_mcp_server_t *srv);
char *cbm_mcp_handle_tool(cbm_mcp_server_t *srv, const char *tool_name, const char *args_json);

#endif
