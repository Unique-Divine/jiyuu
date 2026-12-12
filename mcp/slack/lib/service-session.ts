import type { WebStandardStreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js";
import { CancelledNotificationSchema, isJSONRPCRequest, type JSONRPCMessage } from "@modelcontextprotocol/sdk/types.js";

export class ServiceSession {
  private readonly calls = new Map<string | number, () => void>();
  touched = performance.now();

  constructor(readonly transport: WebStandardStreamableHTTPServerTransport) {}

  get active() {
    return this.calls.size;
  }

  cancel(message: unknown) {
    const cancellation = CancelledNotificationSchema.safeParse(message);
    if (!cancellation.success) return;
    const id = cancellation.data.params.requestId;
    if (id !== undefined) this.calls.get(id)?.();
    return new Response(null, { status: 202 });
  }

  handle(request: Request, track: (completion: Promise<Response>) => void, message?: JSONRPCMessage) {
    this.touched = performance.now();
    if (request.method === "DELETE" && this.active) return new Response(null, { status: 409 });
    if (!isJSONRPCRequest(message)) {
      const completion = this.transport.handleRequest(request, { parsedBody: message });
      track(completion);
      return completion;
    }
    const id = message.id;
    if (this.calls.has(id)) return new Response(null, { status: 400 });
    const canceled = Promise.withResolvers<Response>();
    this.calls.set(id, () => canceled.resolve(new Response(null, { status: 202 })));

    // Consume the SDK stream even if the HTTP caller canceled or disconnected.
    // The handler can still finish a write and the SDK can free its stream entries.
    const completion = this.transport.handleRequest(request, { parsedBody: message }).then(async response => {
      if (!response.body) return response;
      return new Response(await response.arrayBuffer(), response);
    }).finally(() => {
      this.calls.delete(id);
      this.touched = performance.now();
    });
    track(completion);
    return Promise.race([completion, canceled.promise]);
  }
}
