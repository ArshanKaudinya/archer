import { CHANNELS, Channel, Topic } from "./channels";

export interface Notice {
  userId: string;
  topic: Topic;
  text: string;
}

export type Send = (channel: Channel, notice: Notice) => Promise<void>;

export async function notify(send: Send, notice: Notice): Promise<void> {
  await Promise.all(CHANNELS.map((channel) => send(channel, notice)));
}
