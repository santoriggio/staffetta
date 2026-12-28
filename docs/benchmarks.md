# Benchmarks

## Tools on a large repository

Measured on 2026-12-28 with a release build on an Apple M4, on a shallow clone
of `microsoft/vscode`: 21,769 files, about 500 MB. Times are the median of
seven calls with the files already in the system's cache. ripgrep ran with the
same rules (`rg -S -n --hidden -g '!.git'`).

| Search | Staffetta | ripgrep | Matching lines, both | Staffetta's answer | ripgrep's output |
| --- | --- | --- | --- | --- | --- |
| `import` | 342 ms | 493 ms | 211,808 | 9 KB | 41 MB |
| `class \w+Service extends` | 322 ms | 334 ms | 1,703 | 11 KB | 379 KB |
| `async \w+Workspace\(` in `*.ts` | 228 ms | 229 ms | 105 | 12 KB | 19 KB |
| no match | 324 ms | 327 ms | 0 | 11 B | 0 B |

Both use the same libraries, so the same speed is expected. What an agent
gains is the size of the answer: it shows some matches of each file, then how
many the others have.

Listing files takes about 100 ms, and reading 500 lines less than 1 ms.
