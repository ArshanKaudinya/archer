import { Channel, Topic } from "./channels";
import { Preferences, channelsFor } from "./preferences";

export interface Notice {
  userId: string;
  topic: Topic;
  text: string;
}

export type Send = (channel: Channel, notice: Notice) => Promise<void>;

export type LoadPreferences = (userId: string) => Promise<Preferences>;

export async function notify(send: Send, load: LoadPreferences, notice: Notice): Promise<void> {
  const preferences = await load(notice.userId);
  await Promise.all(channelsFor(preferences, notice.topic).map((channel) => send(channel, notice)));
}
