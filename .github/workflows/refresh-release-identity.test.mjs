import assert from "node:assert/strict";
import { test } from "node:test";
import {
  assertReleaseIdentity,
  releaseIdentityConfiguration,
  renewReleaseIdentity,
  secretManagerStore,
} from "./refresh-release-identity.mjs";

const env = {
  MAESTRO_RELEASE_TEST_SESSION_SECRET: "projects/evalops-prod/secrets/maestro-release-test-identity-session",
  MAESTRO_RELEASE_TEST_ORG_ID: "release-org",
  MAESTRO_RELEASE_TEST_WORKSPACE_ID: "release-workspace",
  MAESTRO_RELEASE_TEST_SUBJECT: "release-user",
};
const config = releaseIdentityConfiguration(env);
const claims = {
  active: true,
  token_type: "access",
  sub: "release-user",
  organization_id: "release-org",
  workspace_id: "release-workspace",
  scopes: ["llm_gateway:invoke"],
  aud: ["https://llm-gateway.evalops.dev"],
  exp: Math.floor(Date.now() / 1000) + 300,
};

test("gateway refresh rotates and saves before access validation", async () => {
  const calls = [];
  let saved;
  const renewed = await renewReleaseIdentity(
    { type: "oauth", access: "old-access", refresh: "old-refresh", expires: Date.now() },
    config,
    async (tokens) => { saved = tokens; },
    async (url, options) => {
      calls.push({ url, options });
      if (url.endsWith("/token")) {
        assert.equal(options.headers["content-type"], "application/x-www-form-urlencoded");
        assert.deepEqual(
          Object.fromEntries(options.body),
          {
            client_id: "conductor-chrome-extension",
            grant_type: "refresh_token",
            refresh_token: "old-refresh",
            resource: "https://llm-gateway.evalops.dev",
          },
        );
        return Response.json({ access_token: "new-access", refresh_token: "new-refresh", token_type: "Bearer", expires_in: 300 });
      }
      assert.equal(options.headers.authorization, "Bearer new-access");
      return Response.json(claims);
    },
  );
  assert.equal(renewed.access, "new-access");
  assert.equal(saved.refresh, "new-refresh");
  assert.equal(calls.length, 2);
});

test("identity admission rejects service tokens and tenant drift", () => {
  for (const change of [{ token_type: "service" }, { organization_id: "other-org" }, { sub: "other-user" }, { scopes: [] }]) {
    assert.throws(() => assertReleaseIdentity({ ...claims, ...change }, config), /does not match/);
  }
});

test("configuration requires a distinct managed session and exact tenant binding", () => {
  assert.throws(
    () => releaseIdentityConfiguration({ ...env, MAESTRO_RELEASE_TEST_SESSION_SECRET: "not-a-resource" }),
    /Secret Manager resource/,
  );
  assert.throws(() => releaseIdentityConfiguration({ ...env, MAESTRO_RELEASE_TEST_SUBJECT: "" }), /MAESTRO_RELEASE_TEST_SUBJECT/);
});

test("secret manager store uses the auth step's minted token without gcloud", async () => {
  const requests = [];
  const store = await secretManagerStore(config, {
    env: { MAESTRO_RELEASE_TEST_GCP_ACCESS_TOKEN: " minted-token \n" },
    run: async () => {
      throw new Error("gcloud must not run");
    },
    fetcher: async (url, init) => {
      requests.push({ url, authorization: init.headers.authorization });
      return new Response(JSON.stringify({ payload: { data: Buffer.from('{"refresh":"r"}').toString("base64") } }));
    },
  });
  assert.deepEqual(await store.read(), { refresh: "r" });
  assert.deepEqual(requests, [
    {
      url: "https://secretmanager.googleapis.com/v1/projects/evalops-prod/secrets/maestro-release-test-identity-session/versions/latest:access",
      authorization: "Bearer minted-token",
    },
  ]);
});

test("secret manager store falls back to gcloud and fails closed without a token", async () => {
  const viaGcloud = await secretManagerStore(config, {
    env: {},
    run: async () => ({ stdout: "gcloud-token\n" }),
    fetcher: async (_url, init) => {
      assert.equal(init.headers.authorization, "Bearer gcloud-token");
      return new Response("{}");
    },
  });
  await viaGcloud.save({ refresh: "next" });
  for (const run of [async () => ({ stdout: "  " }), async () => { throw new Error("ENOENT"); }]) {
    await assert.rejects(
      secretManagerStore(config, { env: {}, run, fetcher: async () => assert.fail("no request without a token") }),
      /could not obtain a Secret Manager access token/,
    );
  }
});
