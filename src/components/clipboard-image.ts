type ClipboardImageData = {
  items?: ArrayLike<Pick<DataTransferItem, 'kind' | 'type' | 'getAsFile'> | null>;
  files?: ArrayLike<File>;
};

export function imageFromClipboard(clipboard: ClipboardImageData | null | undefined): File | null {
  for (const item of Array.from(clipboard?.items ?? [])) {
    if (item?.kind === 'file' && item.type.startsWith('image/')) {
      const image = item.getAsFile();
      if (image) return image;
    }
  }
  return Array.from(clipboard?.files ?? []).find(file => file.type.startsWith('image/')) ?? null;
}
