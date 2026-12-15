import { pathToFileURL } from "node:url";

// Use the same admission fields as the released native agent. This is a
// prerequisite check, never a replacement for the installed replay canary.
export async function checkReleaseIdentity(env, request = fetch) {
  const token = env.MAESTRO_EVALOPS_ACCESS_TOKEN?.trim();
  const organization = env.MAESTRO_EVALOPS_ORG_ID?.trim();
  const workspace = env.MAESTRO_RELEASE_TEST_WORKSPACE_ID?.trim();
  if (!token || !organization || !workspace) {
    throw new Error("The release-test workload token was not issued; the npm-release environment must provide the release-test tenant variables.");
  }
  let response;
  try {
    response = await request("https://identity.evalops.dev/v1/tokens/introspect", {
      method: "POST",
      headers: { authorization: `Bearer ${token}` },
      redirect: "error",
      signal: AbortSignal.timeout(5000),
    });
  } catch {
    throw new Error("Release-test Identity verification could not connect; publication has not started.");
  }
  if (!response.ok) throw new Error("Release-test Identity rejected the workload token; publication has not started.");
  let identity;
  try { identity = await response.json(); } catch {
    throw new Error("Release-test Identity returned an invalid response.");
  }
  if (!identity || typeof identity !== "object" || Array.isArray(identity)) throw new Error("Release-test Identity returned an invalid response.");
  const scopes = [...(Array.isArray(identity.scopes) ? identity.scopes : []), ...(typeof identity.scope === "string" ? identity.scope.split(/\s+/) : [])];
  // The token is the release-test workload principal's service token: never
  // a person's session, and never wider than llm_gateway:invoke.
  if (identity.active !== true || identity.token_type !== "service" ||
      typeof identity.service !== "string" || !identity.service.startsWith("wpr_") ||
      identity.organization_id !== organization ||
      identity.workspace_id !== workspace ||
      !scopes.includes("llm_gateway:invoke") ||
      scopes.some((scope) => scope !== "llm_gateway:invoke")) {
    throw new Error("Release-test Identity must be active, issued to the release-test workload principal in the configured organization and workspace, and scoped only to llm_gateway:invoke.");
  }
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  try {
    await checkReleaseIdentity(process.env);
    console.log("Release-test Identity verified; no model request was sent.");
  } catch (error) {
    console.error(error.message);
    process.exitCode = 1;
  }
}
