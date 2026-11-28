import glyphs from "../images/icons/dist/operator-icons.json";

export function brandIconName(name: string | null | undefined): string | undefined {
  return name && Object.hasOwn(glyphs, name) ? name : undefined;
}

export function codingAgentIconName(tool: string): string | undefined {
  return brandIconName(tool === "grok" ? "xai" : tool);
}
