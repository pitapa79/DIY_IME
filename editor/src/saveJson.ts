type SaveFilePicker = (options: {
  suggestedName: string;
  types: { description: string; accept: Record<string, string[]> }[];
  excludeAcceptAllOption: boolean;
}) => Promise<FileSystemFileHandle>;

export async function saveJson(name: string, contents: string, originalName?: string): Promise<boolean> {
  if (import.meta.env.VITE_DISTRIBUTION === '1' && new URLSearchParams(location.search).get('desktop') === '1') {
    const picker = (window as Window & { showSaveFilePicker?: SaveFilePicker }).showSaveFilePicker;
    if (!picker) throw Error('Windows save dialog unavailable');
    const safeName = name.replace(/[<>:"/\\|?*\u0000-\u001f]/g, '_');
    let file: FileSystemFileHandle;
    try {
      file = await picker.call(window, {
        suggestedName: safeName,
        types: [{ description: 'JSON', accept: { 'application/json': ['.json'] } }],
        excludeAcceptAllOption: true,
      });
    } catch (error) {
      if (error instanceof DOMException && error.name === 'AbortError') return false;
      throw error;
    }
    if (originalName && file.name.toLowerCase() === originalName.toLowerCase()) throw Error('Choose a different file name');
    const stream = await file.createWritable();
    try {
      await stream.write(contents);
      await stream.close();
    } catch (error) {
      await stream.abort().catch(() => {});
      throw error;
    }
    return true;
  }

  const url = URL.createObjectURL(new Blob([contents], { type: 'application/json' }));
  try {
    const link = document.createElement('a');
    link.href = url;
    link.download = name;
    link.click();
  } finally {
    setTimeout(() => URL.revokeObjectURL(url), 1000);
  }
  return true;
}
