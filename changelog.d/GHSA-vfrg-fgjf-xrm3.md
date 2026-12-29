### Security

- `caches` reads a saved scan's rows a page at a time, and a crafted saved scan whose pages lead back to earlier ones made a page start before the one it followed, so that `caches` read the same rows again for ever at one core; over MCP, `duscope_caches` was answered at its deadline while its verb ran on, and no later call of the session was answered. Each page's rows are now held to the ids it asked for, in id order: a saved scan whose rows come out of that order fails `index_corrupt`, exit 5, at that page, from a shell as in a tool call. (GHSA-vfrg-fgjf-xrm3)
