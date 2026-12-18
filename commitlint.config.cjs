module.exports = {
  extends: ["@commitlint/config-conventional"],

  rules: {
    "type-enum": [
      1,
      "always",
      [
        "build",
        "chore",
        "ci",
        "docs",
        "feat",
        "fix",
        "perf",
        "refactor",
        "revert",
        "style",
        "test",
      ],
    ],

    "scope-enum": [
      2,
      "always",
      ["core", "cli", "mcp", "docs", "research", "config", "ci", "vault", "security", "nask", "deps", "release"],
    ],

    "body-max-line-length": [1, "always", 200],
    "header-max-length": [2, "always", 120],
    "subject-case": [0, "always", "sentence-case"],
  },

  ignores: [(commit) => /^Merge/i.test(commit)],
};
