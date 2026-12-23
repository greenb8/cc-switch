import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { AddProviderDialog } from "@/components/providers/AddProviderDialog";
import { EditProviderDialog } from "@/components/providers/EditProviderDialog";
import type { HermesTarget, Provider } from "@/types";
import { renderWithQueryClient } from "../utils/testQueryClient";
import { server } from "../msw/server";

const TAURI = "http://tauri.local";

vi.mock("@/components/JsonEditor", () => ({
  default: ({ value }: { value: string }) => (
    <textarea readOnly value={value} />
  ),
}));

const targets: HermesTarget[] = [
  {
    path: "/h",
    name: "default",
    kind: "primary",
    selected: false,
    status: "added",
  },
  {
    path: "/h/profiles/alpha",
    name: "alpha",
    kind: "profile",
    selected: true,
    status: "added",
  },
  {
    path: "/h/profiles/beta",
    name: "beta",
    kind: "profile",
    selected: false,
    status: "notAdded",
  },
];

const acme: Provider = {
  id: "acme",
  name: "Acme",
  settingsConfig: {
    name: "acme",
    base_url: "https://a.example/v1",
    api_key: "test-key",
  },
};

const box = (name: string) => screen.findByRole("checkbox", { name });

describe("Hermes targets in the provider dialogs", () => {
  beforeEach(() => {
    server.use(
      http.post(`${TAURI}/list_hermes_targets`, async ({ request }) => {
        const { providerId } = (await request.json()) as {
          providerId?: string;
        };
        // Like the backend: ticks belong to a saved provider.
        return HttpResponse.json(
          targets.map((target) => ({
            ...target,
            selected: target.selected && providerId === "acme",
          })),
        );
      }),
      http.post(`${TAURI}/get_hermes_live_provider_ids`, () =>
        HttpResponse.json(["acme"]),
      ),
    );
  });

  function openEdit() {
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    renderWithQueryClient(
      <EditProviderDialog
        open
        appId="hermes"
        provider={acme}
        onOpenChange={vi.fn()}
        onSubmit={onSubmit}
      />,
    );
    return onSubmit;
  }

  it("sends no ticks when they were not touched, so the saved ones stay", async () => {
    const onSubmit = openEdit();
    await box("alpha");
    await userEvent.click(screen.getByRole("button", { name: "common.save" }));

    await waitFor(() => expect(onSubmit).toHaveBeenCalledTimes(1));
    expect(onSubmit.mock.calls[0][0]).not.toHaveProperty("hermesTargets");
  });

  it("sends the changed ticks with the edit", async () => {
    const onSubmit = openEdit();
    await userEvent.click(await box("alpha"));
    await userEvent.click(await box("beta"));
    await userEvent.click(screen.getByRole("button", { name: "common.save" }));

    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({ hermesTargets: ["/h/profiles/beta"] }),
      ),
    );
  });

  it("locks the key of a provider that is only in a profile", async () => {
    server.use(
      http.post(`${TAURI}/get_hermes_live_provider_ids`, () =>
        HttpResponse.json([]),
      ),
      http.post(`${TAURI}/get_hermes_provider_targets`, () =>
        HttpResponse.json({ acme: ["alpha"] }),
      ),
    );
    openEdit();

    expect(
      await screen.findByText("hermes.form.providerKeyLockedHint"),
    ).toBeInTheDocument();
    expect(document.getElementById("hermes-key")).toBeDisabled();
  });

  it("adds a provider to a profile only", async () => {
    const onSubmit = vi.fn().mockResolvedValue(undefined);
    renderWithQueryClient(
      <AddProviderDialog
        open
        appId="hermes"
        onOpenChange={vi.fn()}
        onSubmit={onSubmit}
      />,
    );
    await userEvent.click(
      await screen.findByRole("button", { name: /providerPreset.custom/ }),
    );
    await userEvent.type(
      await screen.findByLabelText(/^provider\.name/),
      "Acme",
    );
    const key = document.getElementById("hermes-key") as HTMLInputElement;
    await userEvent.clear(key);
    await userEvent.type(key, "acme-two");
    const fill = (id: string, text: string) =>
      userEvent.type(document.getElementById(id) as HTMLInputElement, text);
    await fill("hermes-baseurl", "https://a.example/v1");
    await fill("apiKey", "test-key");
    await userEvent.click(await box("default"));
    await userEvent.click(await box("beta"));
    await userEvent.click(screen.getByRole("button", { name: "common.add" }));

    await waitFor(() =>
      expect(onSubmit).toHaveBeenCalledWith(
        expect.objectContaining({
          providerKey: "acme-two",
          addToLive: false,
          hermesTargets: ["/h/profiles/beta"],
        }),
      ),
    );
  });
});
