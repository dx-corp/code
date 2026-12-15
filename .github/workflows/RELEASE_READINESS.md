# Release readiness

The `release.yml` publisher checks the release-test workload token before any npm publication. GitHub release finalization also requires the installed registry replay canary to pass. A refused or missing token fails the run; it never disables the replay.

No person signs in and no credential is stored. Each job that needs Identity asks GitHub Actions for an OIDC assertion with audience `https://identity.deixic.com/v1/workload-federation/exchange` and exchanges it at that endpoint (`release-identity-token.mjs`). Identity's workload federation admits only the declared rule for this repository's `release.yml` on `refs/heads/main`, in the `npm-release` environment, on a self-hosted runner, for `workflow_dispatch` or `repository_dispatch`. It returns a service token of at most five minutes for the release-test workload principal, bound to the release-test organization and workspace and scoped only to `llm_gateway:invoke`. The rule is declared in dx-corp/mono under `rust/services/identity/workload-federation/`; changing who may mint this token is a reviewed change there.

In the protected `npm-release` environment, configure `MAESTRO_RELEASE_TEST_ORG_ID` and `MAESTRO_RELEASE_TEST_WORKSPACE_ID`: the release-test tenant named by that rule. Both jobs need `id-token: write`.

Identity remains the authority for validity, revocation, organization, and workspace. Preflight calls the production introspection endpoint with a five-second deadline and refuses redirects, and requires an active service token for a `wpr_` workload principal in the configured tenant with exactly `llm_gateway:invoke`. It sends no model request and prints no token or response body. The canary issues its token only after npm serves the version, so the replay runs inside the token's lifetime.

For both `@evalops/deixic-code` and `@evalops/maestro`, npm trusted publishing should identify `evalops/maestro`, workflow `release.yml`, environment `npm-release`. The first publication of a new package may require an account owner to bootstrap it before that association can be configured.

npm can expose immutable version metadata before its package index. The publisher reconciles the exact tarball integrity through either endpoint, then waits up to five minutes for matching package-index metadata. A mismatch fails immediately. A timeout can be retried after propagation; never move a tag or replace an npm version to resolve it.
