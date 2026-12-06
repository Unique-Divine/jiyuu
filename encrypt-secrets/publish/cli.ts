#!/usr/bin/env node
import { spawn } from "node:child_process";
import { resolveBinary } from "./resolve.ts";

try {
  const binary = resolveBinary();
  const child = spawn(binary, process.argv.slice(2), { stdio: "inherit" });
  child.once("error", () => {
    console.error("Could not start the encrypt-secrets executable");
    process.exitCode = 1;
  });
  child.once("exit", (code, signal) => {
    if (signal) process.kill(process.pid, signal);
    else process.exitCode = code ?? 1;
  });
} catch (error) {
  console.error(error instanceof Error ? error.message : "encrypt-secrets startup failed");
  process.exitCode = 1;
}
