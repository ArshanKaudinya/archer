export const CHANNELS = ["email", "push"] as const;

export type Channel = (typeof CHANNELS)[number];

export type Topic = "mention" | "reply" | "digest";
