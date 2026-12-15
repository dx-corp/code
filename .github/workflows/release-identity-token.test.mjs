import assert from "node:assert/strict";
import { mkdtempSync, readFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { exchangeUrl, exportReleaseIdentity, mintReleaseIdentity } from "./release-identity-token.mjs";

const env = {
  MAESTRO_RELEASE_TEST_ORG_ID: "release-org",
  MAESTRO_RELEASE_TEST_WORKSPACE_ID: "release-workspace",
  ACTIONS_ID_TOKEN_REQUEST_URL: "https://pipelines.actions.example/oidc?api-version=2.0",
  ACTIONS_ID_TOKEN_REQUEST_TOKEN: "runner-request-token",
};
const exchanged = {
  access_token: "service-bearer",
  token_type: "Bearer",
  expires_at: "2026-12-15T00:05:00Z",
  organization_id: "release-org",
  workspace_id: "release-workspace",
  principal_id: "wpr_release",
  rule_id: "wrl_release",
  scopes: ["llm_gateway:invoke"],
};

function fakeFetch(result = exchanged, calls = []) {
  return async (url, options) => {
    calls.push({ url: String(url), options });
    if (String(url).startsWith("https://pipelines.actions.example/")) {
      return Response.json({ value: "github-assertion" });
    }
    return Response.json(result);
  };
}

test("exchanges a GitHub assertion for the federation audience", async () => {
  const calls = [];
  const minted = await mintReleaseIdentity(env, fakeFetch(exchanged, calls));
  assert.equal(minted.accessToken, "service-bearer");
  const oidc = new URL(calls[0].url);
  assert.equal(oidc.searchParams.get("audience"), exchangeUrl);
  assert.equal(calls[0].options.headers.authorization, "bearer runner-request-token");
  assert.equal(calls[0].options.redirect, "error");
  assert.equal(calls[1].url, exchangeUrl);
  assert.equal(calls[1].options.method, "POST");
  assert.equal(calls[1].options.redirect, "error");
  assert.deepEqual(JSON.parse(calls[1].options.body), { assertion: "github-assertion" });
});

test("missing OIDC permission or tenant variables fail before any request", async () => {
  for (const name of Object.keys(env)) {
    await assert.rejects(
      mintReleaseIdentity({ ...env, [name]: "" }, () => assert.fail("unexpected request")),
      new RegExp(name),
    );
  }
});

for (const change of [
  { organization_id: "other-org" },
  { workspace_id: "other-workspace" },
  { principal_id: "user_123" },
  { scopes: [] },
  { scopes: ["llm_gateway:invoke", "console:write"] },
  { access_token: "" },
]) {
  test(`rejects an exchange outside the release-test grant ${JSON.stringify(change)}`, async () => {
    await assert.rejects(mintReleaseIdentity(env, fakeFetch({ ...exchanged, ...change })), /release-test tenant/);
  });
}

test("refusals and transport errors never echo bearer values", async () => {
  const refusals = [
    async (url) => String(url).startsWith("https://pipelines") ? new Response("runner-request-token", { status: 403 }) : assert.fail(),
    async (url) => String(url).startsWith("https://pipelines") ? Response.json({ value: "github-assertion" }) : new Response("github-assertion", { status: 403 }),
    async () => { throw new Error("runner-request-token"); },
  ];
  for (const fetcher of refusals) {
    await assert.rejects(mintReleaseIdentity(env, fetcher), (error) =>
      !error.message.includes("runner-request-token") && !error.message.includes("github-assertion"));
  }
});

test("export masks the token and hands it to later steps only through GITHUB_ENV", async () => {
  const dir = mkdtempSync(join(tmpdir(), "release-identity-"));
  const githubEnv = join(dir, "env");
  const lines = [];
  const original = console.log;
  console.log = (line) => lines.push(line);
  try {
    await exportReleaseIdentity({ ...env, GITHUB_ENV: githubEnv }, fakeFetch());
  } finally {
    console.log = original;
  }
  assert.deepEqual(lines, ["::add-mask::service-bearer"]);
  assert.equal(readFileSync(githubEnv, "utf8"), "MAESTRO_EVALOPS_ACCESS_TOKEN=service-bearer\n");
});
