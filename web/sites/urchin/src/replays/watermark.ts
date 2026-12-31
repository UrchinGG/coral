const LOGO = "/brand/urchin.svg";
const FONT = "Minecraft";
const HEIGHT = 0.05;
const TEXT_SIZE = 0.72;
const OPACITY = 0.85;

/** Firefox stretches an SVG that has no size of its own, so this gives it one. */
const loadLogo = async (size: number) => {
  const text = await (await fetch(LOGO)).text();
  const svg = new DOMParser().parseFromString(text, "image/svg+xml");
  svg.documentElement.setAttribute("width", String(size));
  svg.documentElement.setAttribute("height", String(size));
  const logo = new Image();
  logo.src = `data:image/svg+xml,${encodeURIComponent(new XMLSerializer().serializeToString(svg))}`;
  await logo.decode();
  return logo;
};

const drawMark = async (height: number, text: string) => {
  const font = `${Math.round(height * TEXT_SIZE)}px ${FONT}`;
  const [logo] = await Promise.all([
    loadLogo(height),
    document.fonts.load(font, text),
  ]);
  const gap = Math.round(height * 0.25);
  const shadow = Math.max(Math.round((height * TEXT_SIZE) / 9), 1);

  const mark = new OffscreenCanvas(1, 1);
  const context = mark.getContext("2d")!;
  context.font = font;
  const width = Math.ceil(context.measureText(text).width);
  mark.width = height + gap + width + shadow;
  mark.height = height + shadow;
  context.globalAlpha = OPACITY;
  context.imageSmoothingEnabled = false;
  context.drawImage(logo, 0, 0, height, height);
  context.font = font;
  context.textBaseline = "middle";
  context.fillStyle = "#3f3f3f";
  context.fillText(text, height + gap + shadow, height / 2 + shadow);
  context.fillStyle = "#ffffff";
  context.fillText(text, height + gap, height / 2);
  return context.getImageData(0, 0, mark.width, mark.height);
};

/** The Urchin logo and address, and where they go in a picture of this size. */
export const watermark = async (
  width: number,
  height: number,
  recorded: boolean,
) => {
  const size = Math.round(Math.min(width, height) * HEIGHT);
  const mark = await drawMark(size, recorded ? "urchin.gg" : "Urchin.gg");
  const margin = Math.round(size * 0.6);
  return {
    rgba: new Uint8Array(mark.data.buffer),
    width: mark.width,
    x: width - mark.width - margin,
    y: height - mark.height - margin,
  };
};
