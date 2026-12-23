// Usage: node cli.js --pattern foo <<< "hello world"
const lines = process.stdin.read().split("\n");
const filtered = lines.filter((line) => line.includes("foo"));
process.stdout.write(filtered.join("\n"));
