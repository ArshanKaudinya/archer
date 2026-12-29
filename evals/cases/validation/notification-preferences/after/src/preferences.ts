import { CHANNELS, Channel, Topic } from "./channels";

/** What a user has switched on or off. Anything they never touched is missing. */
export type Preferences = Partial<Record<Topic, Partial<Record<Channel, boolean>>>>;

const DEFAULTS: Record<Topic, Record<Channel, boolean>> = {
  mention: { email: true, push: true },
  reply: { email: false, push: true },
  digest: { email: true, push: false },
};

/** The channels `topic` goes to: the user's own choices, then the defaults. */
export function channelsFor(preferences: Preferences, topic: Topic): Channel[] {
  return CHANNELS.filter((channel) => preferences[topic]?.[channel] ?? DEFAULTS[topic][channel]);
}
