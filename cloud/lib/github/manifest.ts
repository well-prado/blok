// The GitHub App manifest flow: the panel posts the manifest to GitHub, GitHub sends the
// user back to /v1/github/callback with a code, and the code converts into the app's keys.
import { github } from "./api";

export interface Manifest {
  name: string;
  url: string;
  hook_attributes: { url: string; active: boolean };
  redirect_url: string;
  setup_url: string;
  setup_on_update: boolean;
  public: false;
  default_permissions: Record<string, "read" | "write">;
  default_events: string[];
}

export function buildManifest({ publicUrl, name }: { publicUrl: string; name: string }): Manifest {
  const base = publicUrl.replace(/\/+$/, "");
  return {
    name,
    url: base,
    hook_attributes: { url: `${base}/v1/github/webhook`, active: true },
    redirect_url: `${base}/v1/github/callback`,
    // After an install (or a change of its repositories) GitHub sends the user back to the panel.
    setup_url: `${base}/projects/new`,
    setup_on_update: true,
    public: false,
    default_permissions: { contents: "read", metadata: "read", pull_requests: "read", statuses: "write" },
    default_events: ["push", "pull_request"],
  };
}

export function manifestFormAction(state: string): string {
  return `https://github.com/settings/apps/new?state=${encodeURIComponent(state)}`;
}

export interface ConvertedApp {
  id: number;
  slug: string;
  client_id: string;
  pem: string;
  webhook_secret: string;
}

/** Trades the one-time code for the new app's id and keys. The call takes no token. */
export async function convertManifestCode(code: string): Promise<ConvertedApp> {
  const app = await github<ConvertedApp>(`/app-manifests/${encodeURIComponent(code)}/conversions`, undefined, {
    method: "POST",
  });
  return { id: app.id, slug: app.slug, client_id: app.client_id, pem: app.pem, webhook_secret: app.webhook_secret };
}
