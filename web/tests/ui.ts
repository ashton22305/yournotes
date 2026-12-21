// What a person does: find by what is on the screen, then click and type.
import { fireEvent, screen } from '@testing-library/svelte';

export const press = async (name: string | RegExp, nth = 0) =>
  fireEvent.click((await screen.findAllByRole('button', { name }))[nth]);
export const type = (label: string | RegExp, value: string) =>
  fireEvent.input(screen.getByLabelText(label), { target: { value } });
export const shown = (text: string | RegExp) => screen.findByText(text);
export const gone = (text: string | RegExp) => screen.queryByText(text) === null;
