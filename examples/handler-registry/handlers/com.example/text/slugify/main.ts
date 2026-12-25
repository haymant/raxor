// Slugify input text. Envelope on stdin, JSON on stdout.
// Erasable TypeScript only (Node native type stripping).
import { readFileSync } from "node:fs";

interface Envelope {
  input: { text?: string };
}

const envelope = JSON.parse(readFileSync(0, "utf8")) as Envelope;
const text: string = envelope.input?.text ?? "";
const slug: string = text
  .toLowerCase()
  .replace(/[^a-z0-9]+/g, "-")
  .replace(/^-+|-+$/g, "");
console.log(JSON.stringify({ slug }));
