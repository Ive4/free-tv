export const playbackRates = [0.5, 0.75, 1, 1.25, 1.5, 2] as const;

export type PlaybackRate = typeof playbackRates[number];

export function isPlaybackRate(value: number): value is PlaybackRate {
  return playbackRates.some(rate => rate === value);
}
