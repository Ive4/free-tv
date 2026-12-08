import { MediaPlayer } from "dashjs";

export function attachDash(video: HTMLVideoElement, url: string, onFailure: () => void) {
  const player = MediaPlayer().create();
  player.updateSettings({
    streaming: { utcSynchronization: { enabled: false } },
  });
  player.on(MediaPlayer.events.ERROR, onFailure);
  player.initialize(video, url, false);
  return () => {
    player.off(MediaPlayer.events.ERROR, onFailure);
    player.destroy();
  };
}
