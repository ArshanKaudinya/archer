import { Template } from "./api";

export type Fetch = (version: string) => Promise<Template>;

/** Loads each template version once and shares the request between labels printed together. */
export class TemplateLoader {
  private readonly loads = new Map<string, Promise<Template>>();

  constructor(private readonly fetch: Fetch) {}

  load(version: string): Promise<Template> {
    let template = this.loads.get(version);
    if (template === undefined) {
      template = this.fetch(version);
      this.loads.set(version, template);
    }
    return template;
  }
}
