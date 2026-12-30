import { render } from 'preact';
import { ago } from './wording.ts';

const root = document.getElementById('app');
if (root) render(<p>{ago(0)}</p>, root);
