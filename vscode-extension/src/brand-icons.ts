import glyphs from "../images/icons/dist/operator-icons.json";

export function brandIconName(name: string | null | undefined): string | undefined {
  return name && Object.hasOwn(glyphs, name) ? name : undefined;
}

const TOOL_ICON_MAP: Record<string, string> = {
  grok: "xai",
  agy: "antigravity",
};

export function codingAgentIconName(tool: string): string | undefined {
  return brandIconName(TOOL_ICON_MAP[tool] ?? tool);
}
