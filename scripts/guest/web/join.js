const picker = document.querySelector("input");
const button = document.querySelector("button");
const status = document.querySelector("output");
picker.onchange = () => {
  button.disabled = !picker.files.length;
  status.textContent = "";
};

button.onclick = async () => {
  const invitation = picker.files[0];
  if (!invitation || !invitation.size || invitation.size > 65536) {
    status.textContent = "Choose the small invitation file your host sent.";
    return;
  }
  picker.disabled = button.disabled = true;
  status.textContent = "Preparing the sample…";
  let worker, timer;
  try {
    const link = (await invitation.text()).trim();
    if (!link.startsWith("peerdrop://v2/") || !link.includes("?m=push") || !link.includes("#pdt_")) throw Error();
    const response = await fetch("./sample.bin", { redirect: "error" });
    if (!response.ok) throw Error();
    const data = await response.arrayBuffer();
    if (data.byteLength !== 1048576) throw Error();
    const hash = new Uint8Array(await crypto.subtle.digest("SHA-256", data));
    const hex = Array.from(hash, b => b.toString(16).padStart(2, "0")).join("");
    if (hex !== "a4f60230a68cc7015c372bb8f667c3fa529d380556bbabcfa16a32fbc13e566f") throw Error();
    const file = new File([data], "sample.bin");
    const delivery = crypto.randomUUID();
    worker = new Worker("./worker.js", { type: "module" });
    status.textContent = "Connecting through the relay…";
    const start = performance.now();
    await new Promise((resolve, reject) => {
      timer = setTimeout(reject, 120000);
      worker.onerror = () => reject();
      worker.onmessage = ({ data: result }) => {
        if ("wrong" in result) return reject();
        if (result.id === 1) {
          status.textContent = "Sending 1 MiB…";
          worker.postMessage({ id: 2, do: "send", link, delivery, named: false,
            files: [{ path: file.name, file }] });
        }
        if (result.event !== "ended" || result.delivery !== delivery) return;
        const items = result.items;
        if (result.cancelled || result.error || result.declined || items?.length !== 1 ||
            items[0].path !== file.name || items[0].end !== "saved") return reject();
        resolve();
      };
      worker.postMessage({ id: 1, do: "start", downloads: true, open: false, name: "Guest" });
    });
    status.textContent = "Receipt confirmed · 1 MiB via relay · " +
      Math.round(performance.now() - start) + " ms. Ask the host to confirm the checksum.";
  } catch {
    status.textContent = "Test incomplete. Check your connection and ask for a fresh invitation.";
  } finally {
    clearTimeout(timer);
    worker?.terminate();
    picker.value = "";
    picker.disabled = false;
  }
};
