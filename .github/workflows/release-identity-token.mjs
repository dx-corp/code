import { appendFileSync } from "node:fs";
import { pathToFileURL } from "node:url";

// The release-test lane authenticates as a workload, never as a person.
// GitHub Actions signs an OIDC assertion for this job; Identity's workload
// federation checks it against the declared rule for release.yml on main in
// the npm-release environment and returns a service token of at most five
// minutes, bound to the release-test tenant and scoped to llm_gateway:invoke.
export const exchangeUrl = "https://identity.deixic.com/v1/workload-federation/exchange";
const requiredScope = "llm_gateway:invoke";

function required(env, name) {
  const value = env[name]?.trim();
  if (!value) throw new Error(`Missing ${name}; the job needs id-token: write and the npm-release environment.`);
  return value;
}

export function releaseIdentityConfiguration(env = process.env) {
  return {
    organizationId: required(env, "MAESTRO_RELEASE_TEST_ORG_ID"),
    workspaceId: required(env, "MAESTRO_RELEASE_TEST_WORKSPACE_ID"),
    oidcRequestUrl: required(env, "ACTIONS_ID_TOKEN_REQUEST_URL"),
    oidcRequestToken: required(env, "ACTIONS_ID_TOKEN_REQUEST_TOKEN"),
  };
}

async function boundedJson(response, label) {
  const text = await response.text();
  if (text.length > 131072) throw new Error(`${label} returned an oversized response.`);
  try {
    return JSON.parse(text);
  } catch {
    throw new Error(`${label} returned malformed JSON.`);
  }
}

export async function githubAssertion(config, fetcher = fetch) {
  const url = new URL(config.oidcRequestUrl);
  if (url.protocol !== "https:") throw new Error("GitHub OIDC request URL must be HTTPS.");
  url.searchParams.set("audience", exchangeUrl);
  let response;
  try {
    response = await fetcher(url, {
      headers: { authorization: `bearer ${config.oidcRequestToken}` },
      redirect: "error",
      signal: AbortSignal.timeout(10000),
    });
  } catch {
    throw new Error("GitHub OIDC could not be reached.");
  }
  if (!response.ok) throw new Error(`GitHub OIDC request failed (${response.status}).`);
  const body = await boundedJson(response, "GitHub OIDC");
  if (typeof body?.value !== "string" || !body.value) throw new Error("GitHub OIDC returned no assertion.");
  return body.value;
}

export function assertReleaseExchange(result, config) {
  const scopes = Array.isArray(result?.scopes) ? result.scopes : [];
  if (
    typeof result?.access_token !== "string" || !result.access_token ||
    result.organization_id !== config.organizationId ||
    result.workspace_id !== config.workspaceId ||
    typeof result.principal_id !== "string" || !result.principal_id.startsWith("wpr_") ||
    !scopes.includes(requiredScope) ||
    scopes.some((scope) => scope !== requiredScope)
  ) {
    throw new Error("Identity workload exchange did not return the release-test tenant's llm_gateway:invoke token.");
  }
}

export async function mintReleaseIdentity(env = process.env, fetcher = fetch) {
  const config = releaseIdentityConfiguration(env);
  const assertion = await githubAssertion(config, fetcher);
  let response;
  try {
    response = await fetcher(exchangeUrl, {
      method: "POST",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ assertion }),
      redirect: "error",
      signal: AbortSignal.timeout(15000),
    });
  } catch {
    throw new Error("Identity workload exchange could not be reached.");
  }
  if (!response.ok) throw new Error(`Identity workload exchange refused the release job (${response.status}).`);
  const result = await boundedJson(response, "Identity workload exchange");
  assertReleaseExchange(result, config);
  return { accessToken: result.access_token, expiresAt: result.expires_at, principalId: result.principal_id };
}

export async function exportReleaseIdentity(env = process.env, fetcher = fetch) {
  const minted = await mintReleaseIdentity(env, fetcher);
  // Mask before the value can reach any later log line.
  console.log(`::add-mask::${minted.accessToken}`);
  if (env.GITHUB_ENV) appendFileSync(env.GITHUB_ENV, `MAESTRO_EVALOPS_ACCESS_TOKEN=${minted.accessToken}\n`);
  return minted;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    const minted = await exportReleaseIdentity();
    console.log(`Release-test workload token issued to ${minted.principalId}, valid until ${minted.expiresAt}.`);
  } catch (error) {
    console.error(error instanceof Error ? error.message : "Release-test workload exchange failed.");
    process.exitCode = 1;
  }
}
