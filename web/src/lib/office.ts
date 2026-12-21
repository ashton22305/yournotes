// Word and PowerPoint files, told by their media type, and what is said about them.
export const isOffice = (type: string) => /word|powerpoint|presentation/.test(type);
export const OFFICE_FACT = 'Text inside images and charts is not read, and the reading order may differ from the file.';
