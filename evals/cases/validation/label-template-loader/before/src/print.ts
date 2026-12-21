import { fetchTemplate } from "./api";

export interface Label {
  templateVersion: string;
  fields: Record<string, string>;
}

export async function renderLabel(label: Label): Promise<string> {
  const template = await fetchTemplate(label.templateVersion);
  return template.body.replace(/\{(\w+)\}/g, (_, name: string) => label.fields[name] ?? "");
}
