import { fetchTemplate } from "./api";
import { TemplateLoader } from "./templates";

export interface Label {
  templateVersion: string;
  fields: Record<string, string>;
}

const templates = new TemplateLoader(fetchTemplate);

export async function renderLabel(label: Label): Promise<string> {
  const template = await templates.load(label.templateVersion);
  return template.body.replace(/\{(\w+)\}/g, (_, name: string) => label.fields[name] ?? "");
}
