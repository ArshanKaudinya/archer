export interface Template {
  version: string;
  widthMm: number;
  heightMm: number;
  body: string;
}

/** A published template version never changes. */
export async function fetchTemplate(version: string): Promise<Template> {
  const response = await fetch(`${process.env.TEMPLATE_URL}/templates/${encodeURIComponent(version)}`, {
    signal: AbortSignal.timeout(3000),
  });
  if (!response.ok) {
    throw new Error(`template ${version}: status ${response.status}`);
  }
  return (await response.json()) as Template;
}
