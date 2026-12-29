import { credentialStatus } from "./encrypted-credentials.ts";

// Send only the sanitized status to the service's private subprocess pipe.
console.log(JSON.stringify(credentialStatus()));
