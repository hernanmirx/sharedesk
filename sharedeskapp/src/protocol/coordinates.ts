export interface NormalizedPoint {
  x: number;
  y: number;
}

/**
 * Map a touch coordinate `(px, py)` inside a container `(containerW, containerH)`
 * displaying an `objectFit="contain"` video stream `(videoW, videoH)` into
 * normalized remote screen coordinates `[0.0, 1.0]`.
 */
export function mapPointToNormalizedVideo(
  px: number,
  py: number,
  containerW: number,
  containerH: number,
  videoW: number,
  videoH: number,
): NormalizedPoint {
  if (containerW <= 0 || containerH <= 0) {
    return { x: 0.5, y: 0.5 };
  }
  const safeVideoW = videoW > 0 ? videoW : containerW;
  const safeVideoH = videoH > 0 ? videoH : containerH;

  const containerAspect = containerW / containerH;
  const videoAspect = safeVideoW / safeVideoH;

  let renderW = containerW;
  let renderH = containerH;
  let offsetX = 0;
  let offsetY = 0;

  if (containerAspect > videoAspect) {
    // Pillarbox (black bars left & right)
    renderH = containerH;
    renderW = containerH * videoAspect;
    offsetX = (containerW - renderW) / 2;
  } else {
    // Letterbox (black bars top & bottom)
    renderW = containerW;
    renderH = containerW / videoAspect;
    offsetY = (containerH - renderH) / 2;
  }

  const nx = Math.max(0, Math.min(1, (px - offsetX) / Math.max(renderW, 1)));
  const ny = Math.max(0, Math.min(1, (py - offsetY) / Math.max(renderH, 1)));
  return { x: nx, y: ny };
}

