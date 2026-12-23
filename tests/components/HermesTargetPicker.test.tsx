import { screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { http, HttpResponse } from "msw";
import { useState } from "react";
import { describe, expect, it, vi } from "vitest";
import {
  HermesTargetPicker,
  type HermesTargetChoice,
} from "@/components/hermes/HermesTargetPicker";
import type { HermesTarget } from "@/types";
import { renderWithQueryClient } from "../utils/testQueryClient";
import { server } from "../msw/server";

const URL = "http://tauri.local";

const target = (
  name: string,
  overrides: Partial<HermesTarget> = {},
): HermesTarget => ({
  path: `/h/profiles/${name}`,
  name,
  kind: "profile",
  selected: false,
  status: "notAdded",
  ...overrides,
});
const root = target("default", { path: "/h", kind: "primary" });

function renderPicker(targets: HermesTarget[], providerId?: string) {
  const listed = vi.fn();
  const choices: HermesTargetChoice[] = [];
  const submitted = vi.fn((event: React.FormEvent) => event.preventDefault());
  server.use(
    http.post(`${URL}/list_hermes_targets`, async ({ request }) => {
      listed(await request.json());
      return HttpResponse.json(targets);
    }),
  );
  const Shell = () => {
    const [choice, setChoice] = useState<HermesTargetChoice>({});
    return (
      <form onSubmit={submitted}>
        <HermesTargetPicker
          providerId={providerId}
          value={choice}
          onChange={(next) => {
            choices.push(next);
            setChoice(next);
          }}
        />
      </form>
    );
  };
  renderWithQueryClient(<Shell />);
  return { listed, submitted, last: () => choices.at(-1) };
}

const box = (name: string) => screen.findByRole("checkbox", { name });

describe("HermesTargetPicker", () => {
  it("starts a new provider in the primary home only", async () => {
    const { last } = renderPicker([root, target("alpha"), target("beta")]);

    expect(await box("default")).toBeChecked();
    expect(await box("default")).toBeEnabled();
    expect(await box("alpha")).not.toBeChecked();
    expect(screen.getByText("/h/profiles/alpha")).toBeInTheDocument();
    expect(last()).toBeUndefined();
  });

  it("can write a new provider to a profile without the primary home", async () => {
    const { last } = renderPicker([root, target("alpha"), target("beta")]);

    await userEvent.click(await box("default"));
    await userEvent.click(await box("alpha"));

    expect(last()).toEqual({
      addToPrimary: false,
      extra: ["/h/profiles/alpha"],
    });
    expect(await box("default")).not.toBeChecked();
    expect(await box("alpha")).toBeChecked();
  });

  it("starts an edit from the saved ticks and leaves the primary home to the card", async () => {
    const { listed, last } = renderPicker(
      [
        { ...root, status: "added" },
        target("alpha", { selected: true, status: "differs" }),
        target("beta"),
      ],
      "acme",
    );

    expect(await box("alpha")).toBeChecked();
    expect(listed).toHaveBeenCalledWith({ providerId: "acme" });
    expect(await box("default")).toBeChecked();
    expect(await box("default")).toBeDisabled();
    expect(screen.getByText("hermes.targets.primaryHint")).toBeInTheDocument();
    expect(
      screen.getByText("hermes.targets.status.differs"),
    ).toBeInTheDocument();

    await userEvent.click(await box("beta"));
    expect(last()).toEqual({
      extra: ["/h/profiles/alpha", "/h/profiles/beta"],
    });
  });

  it("lets a target that is gone be unticked but not ticked", async () => {
    const { last } = renderPicker(
      [
        root,
        target("gone", { selected: true, status: "unavailable" }),
        target("offline", { status: "unavailable" }),
      ],
      "acme",
    );

    expect(await box("offline")).toBeDisabled();
    await userEvent.click(await box("gone"));
    expect(last()).toEqual({ extra: [] });
  });

  it("adds a picked folder without submitting the provider form", async () => {
    const added = vi.fn();
    const { submitted } = renderPicker([root]);
    server.use(
      http.post(`${URL}/pick_directory`, () => HttpResponse.json("/srv/work")),
      http.post(`${URL}/add_hermes_custom_target`, async ({ request }) => {
        added(await request.json());
        return HttpResponse.json(null);
      }),
    );
    await box("default");

    await userEvent.click(
      screen.getByRole("button", { name: "hermes.targets.addCustom" }),
    );
    await userEvent.click(
      screen.getByRole("button", { name: "settings.browseDirectory" }),
    );
    await waitFor(() =>
      expect(screen.getByLabelText("hermes.targets.path")).toHaveValue(
        "/srv/work",
      ),
    );
    expect(screen.getByLabelText("hermes.targets.name")).toHaveValue("work");
    await userEvent.type(
      screen.getByLabelText("hermes.targets.name"),
      "place{Enter}",
    );

    await waitFor(() =>
      expect(added).toHaveBeenCalledWith({
        name: "workplace",
        path: "/srv/work",
      }),
    );
    await waitFor(() =>
      expect(
        screen.queryByLabelText("hermes.targets.path"),
      ).not.toBeInTheDocument(),
    );
    expect(submitted).not.toHaveBeenCalled();
  });

  it("keeps the folder form open and says why a folder was refused", async () => {
    renderPicker([root]);
    server.use(
      http.post(`${URL}/add_hermes_custom_target`, () =>
        HttpResponse.json("This is not a Hermes folder", { status: 500 }),
      ),
    );
    await box("default");
    await userEvent.click(
      screen.getByRole("button", { name: "hermes.targets.addCustom" }),
    );
    await userEvent.type(screen.getByLabelText("hermes.targets.path"), "/tmp");
    await userEvent.type(screen.getByLabelText("hermes.targets.name"), "tmp");
    await userEvent.click(screen.getByRole("button", { name: "common.add" }));

    expect(await screen.findByRole("alert")).toHaveTextContent(
      "This is not a Hermes folder",
    );
    expect(screen.getByLabelText("hermes.targets.path")).toHaveValue("/tmp");
  });

  it("asks before forgetting a custom target, then drops its tick", async () => {
    const removed = vi.fn();
    const work = target("work", { path: "/srv/work", kind: "custom" });
    const { last } = renderPicker([root, target("alpha"), work]);
    server.use(
      http.post(`${URL}/remove_hermes_custom_target`, async ({ request }) => {
        removed(await request.json());
        return HttpResponse.json(null);
      }),
    );
    await userEvent.click(await box("alpha"));
    await userEvent.click(await box("work"));
    // Only folders added by hand can be removed from the list.
    const buttons = screen.getAllByRole("button", {
      name: "hermes.targets.remove",
    });
    expect(buttons).toHaveLength(1);
    await userEvent.click(buttons[0]);
    expect(removed).not.toHaveBeenCalled();
    expect(
      await screen.findByText("hermes.targets.removeMessage"),
    ).toBeInTheDocument();

    await userEvent.click(
      screen.getByRole("button", { name: "hermes.targets.removeConfirm" }),
    );
    await waitFor(() =>
      expect(removed).toHaveBeenCalledWith({ path: "/srv/work" }),
    );
    await waitFor(() =>
      expect(last()).toEqual({ extra: ["/h/profiles/alpha"] }),
    );
  });

  it("says so when the targets cannot be read", async () => {
    server.use(
      http.post(`${URL}/list_hermes_targets`, () =>
        HttpResponse.json("boom", { status: 500 }),
      ),
    );
    renderWithQueryClient(<HermesTargetPicker value={{}} onChange={vi.fn()} />);
    expect(
      await screen.findByText("hermes.targets.loadFailed"),
    ).toBeInTheDocument();
  });

  it.each(["added", "differs"] as const)(
    "asks before taking over an entry the folder already has (%s)",
    async (status) => {
      const { last } = renderPicker(
        [root, target("alpha", { status }), target("beta")],
        "acme",
      );

      await userEvent.click(await box("alpha"));
      expect(last()).toBeUndefined();
      expect(
        screen.getByText("hermes.targets.replaceMessage"),
      ).toBeInTheDocument();
      await userEvent.click(
        screen.getByRole("button", { name: "common.cancel" }),
      );
      expect(last()).toBeUndefined();

      await userEvent.click(await box("alpha"));
      await userEvent.click(
        screen.getByRole("button", { name: "hermes.targets.replaceConfirm" }),
      );
      expect(last()).toEqual({ extra: ["/h/profiles/alpha"] });

      // Not yet beta's business, and unticking alpha again needs no question.
      await userEvent.click(await box("alpha"));
      expect(last()).toEqual({ extra: [] });
    },
  );
});
