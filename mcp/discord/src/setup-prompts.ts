import { createInterface } from "node:readline"
import { Writable } from "node:stream"

export interface SetupPrompts {
  question(prompt: string, callback: (answer: string) => void): void
  secret(prompt: string): Promise<string>
  close(): void
}

export function createSetupPrompts(): SetupPrompts {
  let muted = false
  const output = new Writable({
    write(chunk, encoding, callback) {
      if (muted) callback()
      else process.stdout.write(chunk, encoding, callback)
    },
  })
  const terminal = Boolean(process.stdin.isTTY && process.stdout.isTTY)
  const rl = createInterface({
    input: process.stdin,
    output,
    terminal,
    historySize: 0,
  })
  return {
    question: (prompt, callback) => rl.question(prompt, callback),
    async secret(prompt) {
      if (!terminal)
        throw new Error("Enter Slack credentials in a private terminal")
      process.stdout.write(prompt)
      muted = true
      try {
        return await new Promise<string>((resolve, reject) => {
          const closed = () => reject(new Error("Credential input cancelled"))
          rl.once("close", closed)
          rl.question("", (answer) => {
            rl.removeListener("close", closed)
            resolve(answer)
          })
        })
      } finally {
        muted = false
        process.stdout.write("\n")
      }
    },
    close: () => rl.close(),
  }
}
