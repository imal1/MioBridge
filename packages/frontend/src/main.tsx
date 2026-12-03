import React from 'react';
import ReactDOM from 'react-dom/client';
import { BrowserRouter } from 'react-router-dom';
import { App } from './App';
import { getBasePath } from './lib/basePath';
import './styles/globals.css';

ReactDOM.createRoot(document.getElementById('root')!).render(
  <React.StrictMode>
    <BrowserRouter basename={getBasePath() || undefined}>
      <App />
    </BrowserRouter>
  </React.StrictMode>,
);
