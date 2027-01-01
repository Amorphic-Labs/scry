// @vitest-environment node
import { describe, expect, it } from "vite-plus/test";
import { modelName } from "./model-name";

describe("modelName", () => {
  it.each([
    ["claude-opus-5-5", "Opus 5.5"],
    ["claude-sonnet-5-5", "Sonnet 5.5"],
    ["claude-haiku-4", "Haiku 4"],
    ["gpt-6.1-sol", "GPT 6.1 Sol"],
    ["gpt-6-astra", "GPT 6 Astra"],
    ["gpt-5.6-terra", "GPT 5.6 Terra"],
    ["gemini-helium-high", "Gemini Helium High"],
    ["gemini-helium-xhigh", "Gemini Helium Extra High"],
    ["gemini-4-helium", "Gemini 4 Helium"],
    ["gemini-4-hydrogen-high", "Gemini 4 Hydrogen High"],
    ["gemini-4-neon-high", "Gemini 4 Neon High"],
    ["gemini-4-carbon-high", "Gemini 4 Carbon High"],
    ["gemini-4-argon", "Gemini 4 Argon"],
    ["gemini-2.5-flash-lite", "Gemini 2.5 Flash Lite"],
    ["gemini-3.1-pro", "Gemini 3.1 Pro"],
    ["gpt-5.4", "GPT 5.4"],
    ["gpt-5", "gpt-5"],
    ["grok-4.1-fast", "Grok 4.1 Fast"],
    ["grok-bot-default", "Grok Bot Default"],
    ["gemini-custom-high", "gemini-custom-high"],
    ["o4-mini", "o4-mini"],
    ["claude-sonnet-4-20250514", "claude-sonnet-4-20250514"],
    ["claude-opus-5-5-20260101", "claude-opus-5-5-20260101"],
  ])("names %s as %s", (id, name) => {
    expect(modelName(id)).toBe(name);
  });

  it("names a model the API doesn't know", () => {
    expect(modelName(null)).toBe("Unknown model");
  });
});
