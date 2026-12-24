// Serves the videos. For static files, Cloudflare answers a request for one part with the whole
// file. Then Chrome jumps back to the start when someone skips ahead in a video.
export default {
  async fetch(request, env) {
    const file = await env.ASSETS.fetch(request);
    if (file.status !== 200) return file;
    const headers = new Headers(file.headers);
    headers.set("Accept-Ranges", "bytes");
    const range = /^bytes=(\d*)-(\d*)$/.exec(request.headers.get("Range") ?? "");
    const version = request.headers.get("If-Range");
    const isOther = version && version !== file.headers.get("ETag");
    if (request.method !== "GET" || !range || !(range[1] || range[2]) || isOther) {
      return new Response(file.body, { headers });
    }

    // The videos are small enough to keep one in memory.
    const all = await file.arrayBuffer();
    const size = all.byteLength;
    // "-500" asks for the last 500 bytes.
    const first = range[1] ? Number(range[1]) : Math.max(0, size - Number(range[2]));
    const last = range[1] && range[2] ? Math.min(Number(range[2]), size - 1) : size - 1;
    if (first > last) {
      return new Response(null, { status: 416, headers: { "Content-Range": `bytes */${size}` } });
    }
    headers.set("Content-Range", `bytes ${first}-${last}/${size}`);
    headers.delete("Content-Length");
    return new Response(all.slice(first, last + 1), { status: 206, headers });
  },
};
