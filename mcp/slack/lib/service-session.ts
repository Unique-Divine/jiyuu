import type { WebStandardStreamableHTTPServerTransport } from "@modelcontextprotocol/sdk/server/webStandardStreamableHttp.js";
import { CancelledNotificationSchema, isJSONRPCRequest, type JSONRPCMessage } from "@modelcontextprotocol/sdk/types.js";

const MAX_PENDING_CANCELLATIONS = 1_024;

export class ServiceSession {
  private readonly calls = new Map<string | number, { controller: AbortController; cancel: () => void }>();
  private readonly pendingCancellations = new Set<string | number>();
  private readonly exchanges = new Set<() => void>();
  private receiving = 0;
  private closed = false;
  private closing = false;
  touched = performance.now();

  constructor(readonly transport: WebStandardStreamableHTTPServerTransport) {}

  get active() {
    return this.receiving + this.exchanges.size;
  }

  receive() {
    this.receiving++;
    return () => {
      this.receiving--;
      this.touched = performance.now();
      this.closeWhenIdle();
    };
  }

  private closeWhenIdle() {
    if (this.closing && !this.closed && !this.active) void this.transport.close();
  }

  private closeAfterCalls() {
    this.closing = true;
    this.pendingCancellations.clear();
    for (const call of this.calls.values()) call.cancel();
    this.closeWhenIdle();
  }

  closedByTransport() {
    this.closed = true;
    this.pendingCancellations.clear();
    for (const { controller } of this.calls.values()) controller.abort();
    for (const close of this.exchanges) close();
  }

  signalFor(id: string | number) {
    return this.calls.get(id)?.controller.signal;
  }

  cancel(message: unknown) {
    const cancellation = CancelledNotificationSchema.safeParse(message);
    if (!cancellation.success) return;
    const id = cancellation.data.params.requestId;
    if (id !== undefined && !this.closing && !this.closed) {
      const call = this.calls.get(id);
      if (call) call.cancel();
      else {
        this.pendingCancellations.add(id);
        // Close the session on overflow so a canceled request cannot slip through.
        if (this.pendingCancellations.size > MAX_PENDING_CANCELLATIONS) this.closeAfterCalls();
      }
    }
    return new Response(null, { status: 202 });
  }

  handle(request: Request, track: (completion: Promise<Response>) => void, message?: JSONRPCMessage) {
    this.touched = performance.now();
    if (this.closed || (this.closing && request.method !== "DELETE")) return new Response(null, { status: 404 });
    if (request.method === "DELETE" && this.active) {
      this.closeAfterCalls();
      return new Response(null, { status: 409 });
    }
    const id = isJSONRPCRequest(message) ? message.id : undefined;
    if (id !== undefined && this.calls.has(id)) return new Response(null, { status: 400 });
    if (id !== undefined && this.pendingCancellations.delete(id)) return new Response(null, { status: 202 });
    const disconnected = id === undefined ? undefined : request.signal;
    if (disconnected?.aborted) return new Response(null, { status: 202 });

    const closed = Promise.withResolvers<Response>();
    const close = () => closed.resolve(new Response(null, { status: 500 }));
    if (request.method !== "DELETE") this.exchanges.add(close);

    const canceled = id === undefined ? undefined : Promise.withResolvers<Response>();
    let cancel: (() => void) | undefined;
    if (id !== undefined && canceled) {
      const controller = new AbortController();
      cancel = () => {
        controller.abort();
        canceled.resolve(new Response(null, { status: 202 }));
      };
      this.calls.set(id, { controller, cancel });
      disconnected?.addEventListener("abort", cancel, { once: true });
    }

    // Consume the SDK stream even if the HTTP caller canceled or disconnected.
    // The handler can still finish a write and the SDK can free its stream entries.
    const reply = this.transport.handleRequest(request, { parsedBody: message }).then(async response => {
      if (id === undefined || !response.body) return response;
      return new Response(await response.arrayBuffer(), response);
    });
    const completion = Promise.race([reply, closed.promise]).finally(() => {
      if (cancel) disconnected?.removeEventListener("abort", cancel);
      this.exchanges.delete(close);
      if (id !== undefined) this.calls.delete(id);
      this.touched = performance.now();
      this.closeWhenIdle();
    });
    track(completion);
    return canceled ? Promise.race([completion, canceled.promise]) : completion;
  }
}
