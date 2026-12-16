/* ==========================================================================
   UnTread (ut) v0.30 Prototypes — Direction A v2 (Artifact & Process-Visual Stage)
   Inline E3 SVG, Pure-JS SHA-256, Standalone Interactive HTML Artifacts,
   Offline High-Craft SVG Process Captures & Fictional Data.
   100% Fictional Data · Zero real IDs, emails, hostnames, or credentials.
   ========================================================================== */

(function (global) {
  'use strict';

  // Exact E3 three-arc paths from docs/brand/assets/logo-e3-light.svg & logo-e3-dark.svg
  var E3_ARC_GUARD = 'M 59.40 161.52 L 59.44 160.08 L 59.49 158.65 L 59.57 157.21 L 59.68 155.79 L 59.80 154.36 L 59.94 152.94 L 60.10 151.53 L 60.29 150.12 L 60.49 148.72 L 60.72 147.32 L 60.96 145.93 L 61.23 144.55 L 61.51 143.17 L 61.81 141.80 L 62.13 140.43 L 62.47 139.08 L 62.83 137.73 L 63.21 136.38 L 63.60 135.05 L 64.02 133.72 L 64.45 132.41 L 64.89 131.10 L 65.36 129.79 L 65.84 128.50 L 66.33 127.22 L 66.85 125.94 L 67.38 124.68 L 67.92 123.42 L 68.49 122.17 L 69.06 120.93 L 69.65 119.70 L 70.26 118.48 L 70.88 117.27 L 71.52 116.07 L 72.17 114.88 L 72.84 113.70 L 73.52 112.53 L 74.22 111.37 L 74.93 110.21 L 75.65 109.07 L 76.39 107.94 L 77.14 106.82 L 77.90 105.71 L 78.68 104.61 L 79.47 103.53 L 80.27 102.45 L 81.09 101.38 L 81.92 100.33 L 82.77 99.28 L 83.62 98.25 L 84.49 97.22 L 85.37 96.21 L 86.26 95.21 L 87.17 94.23 L 88.09 93.25 L 89.02 92.28 L 89.96 91.33 L 90.92 90.39 L 91.88 89.46 L 92.86 88.54 L 93.85 87.64 L 94.86 86.75 L 95.87 85.87 L 96.90 85.00 L 97.93 84.15 L 98.98 83.30 L 100.04 82.48 L 101.11 81.66 L 102.20 80.86 L 103.29 80.07 L 104.40 79.30 L 105.51 78.54 L 106.64 77.80 L 107.78 77.07 L 108.93 76.35 L 110.08 75.65 L 111.25 74.96 L 112.43 74.29 L 113.62 73.64 L 114.83 73.00 L 116.04 72.37 L 117.26 71.76 L 118.49 71.17 L 119.73 70.60 L 120.98 70.04 L 122.23 69.50 L 123.50 68.97 L 124.78 68.46 L 126.06 67.97 L 127.36 67.50 L 128.66 67.05 L 129.97 66.61 L 131.29 66.20 L 132.62 65.80 L 133.95 65.42 L 135.30 65.06 L 136.64 64.72 L 138.00 64.40 L 139.36 64.10 L 140.73 63.82 L 142.11 63.56 L 143.49 63.32 L 144.87 63.10 L 146.27 62.91 L 147.66 62.73 L 149.06 62.58 L 150.47 62.45 L 151.88 62.34 L 153.29 62.25 L 154.71 62.19 L 156.13 62.15 L 157.55 62.13 L 158.97 62.14 L 160.39 62.17 L 161.82 62.22 L 163.25 62.30 L 164.67 62.41 L 166.10 62.54 L 167.52 62.70 L 168.94 62.89 L 169.51 62.95 L 170.07 62.91 L 170.62 62.75 L 171.12 62.49 L 171.57 62.13 L 171.93 61.70 L 172.21 61.20 L 172.38 60.66 L 172.44 60.09 L 172.40 59.53 L 172.24 58.98 L 171.98 58.47 L 171.62 58.03 L 171.19 57.66 L 170.69 57.39 L 170.15 57.22 L 168.67 56.82 L 167.19 56.43 L 165.71 56.07 L 164.22 55.72 L 162.72 55.39 L 161.21 55.08 L 159.70 54.79 L 158.18 54.53 L 156.66 54.29 L 155.13 54.07 L 153.60 53.87 L 152.06 53.70 L 150.52 53.55 L 148.97 53.43 L 147.42 53.33 L 145.86 53.26 L 144.30 53.21 L 142.74 53.18 L 141.18 53.18 L 139.62 53.21 L 138.05 53.26 L 136.49 53.34 L 134.92 53.44 L 133.35 53.57 L 131.79 53.73 L 130.22 53.91 L 128.66 54.12 L 127.10 54.35 L 125.54 54.62 L 123.98 54.90 L 122.43 55.22 L 120.88 55.56 L 119.34 55.93 L 117.80 56.32 L 116.27 56.75 L 114.74 57.19 L 113.22 57.67 L 111.71 58.17 L 110.20 58.70 L 108.71 59.26 L 107.22 59.84 L 105.74 60.45 L 104.27 61.08 L 102.82 61.74 L 101.37 62.43 L 99.93 63.15 L 98.51 63.88 L 97.10 64.65 L 95.70 65.44 L 94.32 66.26 L 92.95 67.10 L 91.59 67.96 L 90.25 68.85 L 88.93 69.77 L 87.62 70.70 L 86.33 71.67 L 85.05 72.65 L 83.80 73.66 L 82.56 74.69 L 81.34 75.75 L 80.14 76.82 L 78.96 77.92 L 77.80 79.04 L 76.66 80.18 L 75.54 81.34 L 74.44 82.52 L 73.37 83.72 L 72.31 84.94 L 71.28 86.18 L 70.28 87.44 L 69.29 88.72 L 68.33 90.01 L 67.39 91.32 L 66.48 92.65 L 65.59 93.99 L 64.73 95.35 L 63.89 96.72 L 63.08 98.11 L 62.30 99.51 L 61.54 100.93 L 60.80 102.35 L 60.10 103.79 L 59.42 105.25 L 58.77 106.71 L 58.14 108.18 L 57.54 109.67 L 56.97 111.16 L 56.43 112.67 L 55.91 114.18 L 55.42 115.70 L 54.97 117.22 L 54.53 118.76 L 54.13 120.29 L 53.75 121.84 L 53.41 123.39 L 53.09 124.94 L 52.80 126.50 L 52.53 128.06 L 52.30 129.62 L 52.09 131.19 L 51.91 132.76 L 51.76 134.32 L 51.64 135.89 L 51.54 137.46 L 51.47 139.03 L 51.43 140.60 L 51.42 142.16 L 51.43 143.72 L 51.47 145.28 L 51.54 146.84 L 51.63 148.39 L 51.75 149.94 L 51.90 151.49 L 52.07 153.03 L 52.27 154.56 L 52.49 156.09 L 52.74 157.61 L 53.01 159.12 L 53.31 160.63 L 53.63 162.13 L 53.75 162.69 L 53.97 163.21 L 54.29 163.68 L 54.69 164.08 L 55.16 164.39 L 55.69 164.61 L 56.25 164.71 L 56.82 164.71 L 57.37 164.60 L 57.90 164.37 L 58.37 164.06 L 58.77 163.65 L 59.08 163.18 L 59.30 162.65 L 59.40 162.09 Z';
  var E3_ARC_BASE = 'M 93.04 230.39 L 94.06 231.34 L 95.10 232.27 L 96.15 233.18 L 97.23 234.07 L 98.31 234.95 L 99.41 235.81 L 100.53 236.66 L 101.66 237.49 L 102.81 238.30 L 103.97 239.10 L 105.14 239.88 L 106.33 240.64 L 107.53 241.38 L 108.74 242.11 L 109.97 242.82 L 111.21 243.51 L 112.46 244.18 L 113.73 244.83 L 115.00 245.46 L 116.29 246.07 L 117.59 246.66 L 118.90 247.23 L 120.22 247.79 L 121.55 248.32 L 122.89 248.83 L 124.24 249.31 L 125.59 249.78 L 126.96 250.23 L 128.34 250.65 L 129.72 251.05 L 131.11 251.43 L 132.51 251.79 L 133.91 252.12 L 135.32 252.44 L 136.74 252.73 L 138.16 252.99 L 139.59 253.24 L 141.02 253.46 L 142.46 253.65 L 143.90 253.83 L 145.34 253.98 L 146.79 254.10 L 148.24 254.21 L 149.69 254.28 L 151.15 254.34 L 152.60 254.37 L 154.06 254.38 L 155.52 254.36 L 156.98 254.32 L 158.43 254.26 L 159.89 254.17 L 161.34 254.06 L 162.80 253.92 L 164.25 253.76 L 165.70 253.58 L 167.14 253.37 L 168.59 253.14 L 170.03 252.88 L 171.46 252.60 L 172.89 252.30 L 174.32 251.97 L 175.74 251.62 L 177.15 251.25 L 178.56 250.86 L 179.96 250.44 L 181.36 250.00 L 182.74 249.53 L 184.12 249.05 L 185.49 248.54 L 186.85 248.01 L 188.21 247.46 L 189.55 246.88 L 190.88 246.29 L 192.21 245.67 L 193.52 245.03 L 194.82 244.37 L 196.12 243.69 L 197.39 242.99 L 198.66 242.27 L 199.92 241.53 L 201.16 240.77 L 202.39 239.99 L 203.61 239.19 L 204.81 238.37 L 206.00 237.53 L 207.18 236.68 L 208.34 235.80 L 209.48 234.91 L 210.62 234.00 L 211.73 233.08 L 212.83 232.13 L 213.92 231.18 L 214.99 230.20 L 216.04 229.21 L 217.08 228.20 L 218.10 227.18 L 219.10 226.14 L 220.09 225.09 L 221.06 224.02 L 222.01 222.94 L 222.95 221.85 L 223.86 220.74 L 224.76 219.62 L 225.64 218.49 L 226.51 217.34 L 227.35 216.18 L 228.18 215.02 L 228.98 213.84 L 229.77 212.64 L 230.54 211.44 L 231.29 210.23 L 232.03 209.01 L 232.74 207.78 L 233.43 206.54 L 234.11 205.29 L 234.76 204.03 L 235.40 202.77 L 236.02 201.49 L 236.62 200.21 L 237.19 198.92 L 237.75 197.63 L 238.29 196.32 L 238.81 195.02 L 239.32 193.70 L 239.80 192.38 L 240.26 191.06 L 240.70 189.73 L 241.13 188.40 L 241.53 187.06 L 241.92 185.71 L 242.28 184.37 L 242.63 183.02 L 242.96 181.67 L 243.27 180.31 L 243.56 178.96 L 243.84 177.60 L 244.10 176.24 L 244.34 174.87 L 244.56 173.51 L 244.78 172.15 L 244.85 171.58 L 244.80 171.02 L 244.64 170.47 L 244.38 169.96 L 244.02 169.52 L 243.59 169.15 L 243.09 168.88 L 242.55 168.71 L 241.98 168.64 L 241.42 168.69 L 240.87 168.85 L 240.37 169.11 L 239.92 169.47 L 239.56 169.90 L 239.28 170.40 L 239.11 170.94 L 238.75 172.19 L 238.37 173.43 L 237.96 174.65 L 237.53 175.88 L 237.09 177.09 L 236.62 178.29 L 236.14 179.49 L 235.64 180.68 L 235.12 181.86 L 234.58 183.03 L 234.03 184.18 L 233.46 185.33 L 232.88 186.48 L 232.28 187.61 L 231.66 188.73 L 231.03 189.83 L 230.38 190.93 L 229.72 192.02 L 229.05 193.10 L 228.36 194.17 L 227.65 195.22 L 226.93 196.26 L 226.20 197.30 L 225.46 198.32 L 224.70 199.33 L 223.93 200.33 L 223.15 201.31 L 222.35 202.28 L 221.54 203.25 L 220.72 204.19 L 219.89 205.13 L 219.05 206.06 L 218.19 206.97 L 217.33 207.87 L 216.45 208.75 L 215.56 209.63 L 214.67 210.49 L 213.76 211.34 L 212.84 212.17 L 211.92 213.00 L 210.98 213.81 L 210.03 214.60 L 209.08 215.39 L 208.11 216.16 L 207.14 216.91 L 206.16 217.66 L 205.17 218.39 L 204.17 219.10 L 203.17 219.81 L 202.16 220.50 L 201.14 221.18 L 200.11 221.84 L 199.07 222.49 L 198.03 223.13 L 196.98 223.75 L 195.92 224.36 L 194.86 224.96 L 193.79 225.55 L 192.72 226.12 L 191.64 226.67 L 190.55 227.22 L 189.46 227.75 L 188.36 228.26 L 187.25 228.77 L 186.14 229.26 L 185.03 229.73 L 183.91 230.20 L 182.78 230.65 L 181.65 231.08 L 180.52 231.50 L 179.38 231.91 L 178.24 232.31 L 177.09 232.69 L 175.94 233.06 L 174.78 233.42 L 173.62 233.76 L 172.46 234.08 L 171.29 234.40 L 170.12 234.70 L 168.94 234.99 L 167.76 235.26 L 166.58 235.52 L 165.40 235.77 L 164.21 236.00 L 163.02 236.22 L 161.82 236.42 L 160.63 236.62 L 159.43 236.79 L 158.22 236.96 L 157.02 237.11 L 155.81 237.24 L 154.60 237.37 L 153.39 237.47 L 152.18 237.57 L 150.96 237.65 L 149.74 237.71 L 148.52 237.77 L 147.30 237.80 L 146.08 237.83 L 144.86 237.84 L 143.63 237.83 L 142.41 237.81 L 141.18 237.78 L 139.95 237.73 L 138.72 237.67 L 137.49 237.59 L 136.26 237.49 L 135.03 237.39 L 133.80 237.26 L 132.57 237.13 L 131.34 236.97 L 130.11 236.81 L 128.88 236.62 L 127.65 236.42 L 126.42 236.21 L 125.19 235.98 L 123.96 235.74 L 122.74 235.48 L 121.51 235.20 L 120.29 234.91 L 119.07 234.60 L 117.85 234.28 L 116.63 233.94 L 115.42 233.59 L 114.20 233.21 L 112.99 232.83 L 111.79 232.42 L 110.58 232.00 L 109.38 231.57 L 108.19 231.12 L 106.99 230.65 L 105.80 230.16 L 104.62 229.66 L 103.44 229.14 L 102.26 228.61 L 101.09 228.06 L 99.93 227.49 L 98.76 226.91 L 97.61 226.31 L 96.45 225.70 L 95.96 225.41 L 95.43 225.23 L 94.86 225.15 L 94.29 225.18 L 93.74 225.33 L 93.23 225.57 L 92.78 225.92 L 92.40 226.34 L 92.11 226.83 L 91.93 227.37 L 91.85 227.93 L 91.88 228.50 L 92.03 229.05 L 92.28 229.56 L 92.62 230.02 Z';
  var E3_ARC_MAIN = 'M 80.14 209.00 L 81.60 209.06 L 83.05 209.08 L 84.48 209.06 L 85.90 209.02 L 87.31 208.95 L 88.71 208.84 L 90.10 208.71 L 91.48 208.56 L 92.85 208.37 L 94.20 208.16 L 95.54 207.92 L 96.88 207.66 L 98.20 207.37 L 99.50 207.05 L 100.80 206.71 L 102.09 206.34 L 103.36 205.95 L 104.62 205.54 L 105.87 205.10 L 107.11 204.63 L 108.34 204.15 L 109.55 203.64 L 110.75 203.10 L 111.94 202.55 L 113.12 201.97 L 114.29 201.37 L 115.44 200.75 L 116.59 200.11 L 117.72 199.45 L 118.83 198.77 L 119.94 198.07 L 121.03 197.35 L 122.11 196.62 L 123.18 195.86 L 124.24 195.09 L 125.29 194.30 L 126.32 193.49 L 127.34 192.66 L 128.35 191.82 L 129.35 190.97 L 130.34 190.10 L 131.32 189.21 L 132.28 188.31 L 133.24 187.39 L 134.18 186.46 L 135.12 185.52 L 136.04 184.56 L 136.95 183.59 L 137.85 182.61 L 138.74 181.62 L 139.62 180.61 L 140.49 179.60 L 141.35 178.57 L 142.20 177.53 L 143.05 176.49 L 143.88 175.43 L 144.70 174.36 L 145.51 173.28 L 146.32 172.20 L 147.12 171.10 L 147.90 170.00 L 148.68 168.89 L 149.45 167.77 L 150.22 166.65 L 150.97 165.52 L 151.72 164.38 L 152.46 163.23 L 153.19 162.08 L 153.91 160.93 L 154.63 159.77 L 155.34 158.60 L 156.04 157.43 L 156.74 156.25 L 157.43 155.07 L 158.12 153.89 L 158.79 152.70 L 159.47 151.51 L 160.13 150.31 L 160.79 149.12 L 161.45 147.92 L 162.10 146.72 L 162.74 145.51 L 163.38 144.31 L 164.01 143.11 L 164.64 141.90 L 165.27 140.69 L 165.89 139.49 L 166.51 138.28 L 167.12 137.07 L 167.73 135.87 L 168.31 134.73 L 168.89 133.60 L 169.48 132.48 L 170.08 131.36 L 170.68 130.25 L 171.29 129.14 L 171.91 128.04 L 172.54 126.94 L 173.17 125.85 L 173.81 124.76 L 174.46 123.68 L 175.11 122.61 L 175.77 121.54 L 176.43 120.47 L 177.11 119.41 L 177.79 118.36 L 178.47 117.32 L 179.17 116.28 L 179.87 115.24 L 180.58 114.21 L 181.29 113.19 L 182.01 112.17 L 182.74 111.16 L 183.48 110.16 L 184.22 109.16 L 184.97 108.17 L 185.72 107.19 L 186.49 106.21 L 187.26 105.23 L 188.03 104.27 L 188.82 103.31 L 189.61 102.36 L 190.40 101.41 L 191.21 100.47 L 192.02 99.54 L 192.84 98.61 L 193.66 97.69 L 194.49 96.78 L 195.33 95.87 L 196.18 94.97 L 197.03 94.08 L 197.89 93.20 L 198.76 92.32 L 199.63 91.45 L 200.51 90.59 L 201.40 89.73 L 202.29 88.89 L 203.19 88.05 L 204.10 87.21 L 205.02 86.39 L 205.94 85.57 L 206.87 84.76 L 207.80 83.96 L 208.75 83.16 L 209.70 82.38 L 210.66 81.60 L 211.62 80.83 L 212.59 80.07 L 213.57 79.32 L 214.56 78.57 L 215.55 77.83 L 216.55 77.11 L 217.55 76.39 L 218.57 75.68 L 219.59 74.97 L 220.62 74.28 L 221.65 73.59 L 222.69 72.92 L 223.74 72.25 L 224.80 71.59 L 225.86 70.95 L 226.93 70.31 L 228.01 69.68 L 229.09 69.06 L 230.19 68.45 L 231.29 67.84 L 232.39 67.25 L 233.50 66.67 L 234.62 66.10 L 235.75 65.54 L 236.89 64.98 L 238.03 64.44 L 239.18 63.91 L 240.33 63.39 L 241.50 62.88 L 242.67 62.38 L 243.84 61.89 L 245.03 61.41 L 246.22 60.94 L 247.42 60.48 L 248.26 60.12 L 249.02 59.60 L 249.67 58.94 L 250.17 58.17 L 250.51 57.31 L 250.68 56.41 L 250.67 55.49 L 250.48 54.58 L 250.12 53.74 L 249.60 52.98 L 248.94 52.33 L 248.17 51.83 L 247.31 51.49 L 246.41 51.32 L 245.49 51.33 L 244.58 51.52 L 243.26 51.87 L 241.93 52.24 L 240.61 52.62 L 239.30 53.01 L 237.99 53.42 L 236.68 53.83 L 235.38 54.26 L 234.09 54.71 L 232.80 55.16 L 231.52 55.63 L 230.24 56.11 L 228.97 56.60 L 227.70 57.10 L 226.44 57.62 L 225.18 58.15 L 223.93 58.69 L 222.69 59.24 L 221.45 59.81 L 220.22 60.38 L 218.99 60.97 L 217.77 61.57 L 216.56 62.18 L 215.35 62.81 L 214.15 63.44 L 212.95 64.09 L 211.76 64.75 L 210.58 65.42 L 209.41 66.10 L 208.24 66.80 L 207.07 67.50 L 205.92 68.22 L 204.77 68.95 L 203.63 69.69 L 202.49 70.44 L 201.36 71.20 L 200.24 71.97 L 199.13 72.75 L 198.02 73.55 L 196.93 74.35 L 195.83 75.17 L 194.75 76.00 L 193.67 76.84 L 192.60 77.68 L 191.54 78.54 L 190.49 79.41 L 189.44 80.29 L 188.41 81.18 L 187.38 82.08 L 186.35 82.99 L 185.34 83.91 L 184.34 84.84 L 183.34 85.78 L 182.35 86.73 L 181.37 87.69 L 180.40 88.66 L 179.44 89.64 L 178.48 90.63 L 177.54 91.63 L 176.60 92.64 L 175.67 93.66 L 174.75 94.68 L 173.84 95.72 L 172.94 96.77 L 172.05 97.82 L 171.16 98.88 L 170.29 99.96 L 169.43 101.04 L 168.57 102.13 L 167.73 103.23 L 166.89 104.33 L 166.06 105.45 L 165.25 106.57 L 164.44 107.70 L 163.64 108.84 L 162.86 109.99 L 162.08 111.15 L 161.31 112.31 L 160.55 113.49 L 159.81 114.67 L 159.07 115.85 L 158.34 117.05 L 157.63 118.25 L 156.92 119.46 L 156.22 120.68 L 155.54 121.91 L 154.86 123.14 L 154.20 124.38 L 153.54 125.62 L 152.90 126.88 L 152.27 128.13 L 151.68 129.33 L 151.09 130.52 L 150.49 131.71 L 149.90 132.90 L 149.31 134.09 L 148.72 135.27 L 148.13 136.46 L 147.54 137.64 L 146.94 138.81 L 146.35 139.99 L 145.76 141.16 L 145.16 142.32 L 144.56 143.49 L 143.97 144.65 L 143.37 145.80 L 142.76 146.95 L 142.16 148.09 L 141.56 149.23 L 140.95 150.36 L 140.34 151.49 L 139.73 152.61 L 139.11 153.72 L 138.49 154.83 L 137.87 155.93 L 137.25 157.02 L 136.62 158.11 L 135.99 159.19 L 135.35 160.26 L 134.71 161.32 L 134.07 162.38 L 133.42 163.42 L 132.77 164.46 L 132.11 165.49 L 131.45 166.51 L 130.79 167.52 L 130.12 168.51 L 129.44 169.50 L 128.76 170.48 L 128.07 171.45 L 127.38 172.41 L 126.68 173.36 L 125.97 174.30 L 125.26 175.22 L 124.54 176.14 L 123.82 177.04 L 123.09 177.93 L 122.35 178.81 L 121.60 179.68 L 120.85 180.53 L 120.08 181.37 L 119.31 182.20 L 118.53 183.02 L 117.75 183.82 L 116.95 184.62 L 116.15 185.39 L 115.33 186.16 L 114.51 186.91 L 113.68 187.65 L 112.84 188.37 L 111.98 189.08 L 111.12 189.77 L 110.24 190.46 L 109.36 191.12 L 108.46 191.77 L 107.55 192.41 L 106.63 193.04 L 105.69 193.64 L 104.74 194.23 L 103.78 194.81 L 102.81 195.37 L 101.82 195.92 L 100.82 196.45 L 99.80 196.96 L 98.77 197.46 L 97.72 197.94 L 96.65 198.40 L 95.57 198.85 L 94.47 199.28 L 93.36 199.69 L 92.22 200.08 L 91.07 200.46 L 89.91 200.81 L 88.72 201.15 L 87.51 201.47 L 86.29 201.77 L 85.04 202.05 L 83.78 202.31 L 82.49 202.56 L 81.18 202.78 L 79.86 203.00 L 79.28 203.09 L 78.72 203.29 L 78.22 203.59 L 77.78 203.98 L 77.43 204.45 L 77.18 204.99 L 77.03 205.56 L 77.00 206.14 L 77.09 206.72 L 77.29 207.28 L 77.59 207.78 L 77.98 208.22 L 78.45 208.57 L 78.99 208.82 L 79.56 208.97 Z';

  function e3LogoSvg(size) {
    var s = size || 22;
    return (
      '<svg class="ut-logo" xmlns="http://www.w3.org/2000/svg" viewBox="0 0 300 300" width="' + s + '" height="' + s + '" aria-label="UnTread Logo">' +
        '<rect x="1" y="1" width="298" height="298" rx="66" fill="var(--logo-bg)" stroke="var(--logo-stroke)" stroke-width="2"/>' +
        '<path d="' + E3_ARC_GUARD + '" fill="var(--logo-guard)"/>' +
        '<path d="' + E3_ARC_BASE + '" fill="var(--logo-guard)"/>' +
        '<path d="' + E3_ARC_MAIN + '" fill="var(--logo-main)"/>' +
      '</svg>'
    );
  }

  // Pure-JS deterministic SHA-256 (works 100% offline under file:// without crypto.subtle)
  function sha256Hex(ascii) {
    function rightRotate(value, amount) {
      return (value >>> amount) | (value << (32 - amount));
    }
    var bytes = [];
    var str = unescape(encodeURIComponent(ascii));
    for (var i = 0; i < str.length; i++) bytes.push(str.charCodeAt(i));

    var K = [
      0x428a2f98,0x71374491,0xb5c0fbcf,0xe9b5dba5,0x3956c25b,0x59f111f1,0x923f82a4,0xab1c5ed5,
      0xd807aa98,0x12835b01,0x243185be,0x550c7dc3,0x72be5d74,0x80deb1fe,0x9bdc06a7,0xc19bf174,
      0xe49b69c1,0xefbe4786,0x0fc19dc6,0x240ca1cc,0x2de92c6f,0x4a7484aa,0x5cb0a9dc,0x76f988da,
      0x983e5152,0xa831c66d,0xb00327c8,0xbf597fc7,0xc6e00bf3,0xd5a79147,0x06ca6351,0x14292967,
      0x27b70a85,0x2e1b2138,0x4d2c6dfc,0x53380d13,0x650a7354,0x766a0abb,0x81c2c92e,0x92722c85,
      0xa2bfe8a1,0xa81a664b,0xc24b8b70,0xc76c51a3,0xd192e819,0xd6990624,0xf40e3585,0x106aa070,
      0x19a4c116,0x1e376c08,0x2748774c,0x34b0bcb5,0x391c0cb3,0x4ed8aa4a,0x5b9cca4f,0x682e6ff3,
      0x748f82ee,0x78a5636f,0x84c87814,0x8cc70208,0x90befffa,0xa4506ceb,0xbef9a3f7,0xc67178f2
    ];
    var H = [0x6a09e667,0xbb67ae85,0x3c6ef372,0xa54ff53a,0x510e527f,0x9b05688c,0x1f83d9ab,0x5be0cd19];
    var bitLen = bytes.length * 8;
    bytes.push(0x80);
    while ((bytes.length % 64) !== 56) bytes.push(0);
    var hi = Math.floor(bitLen / 0x100000000);
    var lo = bitLen >>> 0;
    bytes.push((hi >>> 24) & 255, (hi >>> 16) & 255, (hi >>> 8) & 255, hi & 255);
    bytes.push((lo >>> 24) & 255, (lo >>> 16) & 255, (lo >>> 8) & 255, lo & 255);

    var w = new Array(64);
    for (var offset = 0; offset < bytes.length; offset += 64) {
      for (var j = 0; j < 16; j++) {
        w[j] = (bytes[offset + j * 4] << 24) |
               (bytes[offset + j * 4 + 1] << 16) |
               (bytes[offset + j * 4 + 2] << 8) |
               (bytes[offset + j * 4 + 3]);
      }
      for (var k = 16; k < 64; k++) {
        var s0 = rightRotate(w[k - 15], 7) ^ rightRotate(w[k - 15], 18) ^ (w[k - 15] >>> 3);
        var s1 = rightRotate(w[k - 2], 17) ^ rightRotate(w[k - 2], 19) ^ (w[k - 2] >>> 10);
        w[k] = (w[k - 16] + s0 + w[k - 7] + s1) | 0;
      }
      var a = H[0], b = H[1], c = H[2], d = H[3], e = H[4], f = H[5], g = H[6], h = H[7];
      for (var m = 0; m < 64; m++) {
        var S1 = rightRotate(e, 6) ^ rightRotate(e, 11) ^ rightRotate(e, 25);
        var ch = (e & f) ^ ((~e) & g);
        var temp1 = (h + S1 + ch + K[m] + w[m]) | 0;
        var S0 = rightRotate(a, 2) ^ rightRotate(a, 13) ^ rightRotate(a, 22);
        var maj = (a & b) ^ (a & c) ^ (b & c);
        var temp2 = (S0 + maj) | 0;
        h = g; g = f; f = e; e = (d + temp1) | 0;
        d = c; c = b; b = a; a = (temp1 + temp2) | 0;
      }
      H[0] = (H[0] + a) | 0; H[1] = (H[1] + b) | 0; H[2] = (H[2] + c) | 0; H[3] = (H[3] + d) | 0;
      H[4] = (H[4] + e) | 0; H[5] = (H[5] + f) | 0; H[6] = (H[6] + g) | 0; H[7] = (H[7] + h) | 0;
    }
    return H.map(function (n) { return ('00000000' + (n >>> 0).toString(16)).slice(-8); }).join('');
  }

  // ==========================================================================
  // Standalone Interactive HTML Artifacts (Rendered Live in 活页 WebView)
  // Full-page responsive webpages — NOT shrunk chat-bubble widgets
  // ==========================================================================

  function buildLatencyReportHtml() {
    return [
      '<!DOCTYPE html>',
      '<html lang="zh-CN">',
      '<head>',
      '<meta charset="UTF-8">',
      '<meta name="viewport" content="width=device-width, initial-scale=1.0">',
      '<title>ut-core · ACP 暖会话预热与 Noise NK 分片延迟基准报告</title>',
      '<style>',
      '*{box-sizing:border-box;margin:0;padding:0}',
      'body{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","Inter","PingFang SC",sans-serif;background:#FBFBFC;color:#0B0B0C;line-height:1.55;-webkit-font-smoothing:antialiased}',
      '.mono{font-family:ui-monospace,"SF Mono",Menlo,Consolas,monospace;font-variant-numeric:tabular-nums}',
      '.page{max-width:1120px;margin:0 auto;padding:36px 40px 64px}',
      'header{display:flex;justify-content:space-between;align-items:flex-end;gap:24px;padding-bottom:24px;border-bottom:1px solid rgba(10,20,40,0.09);flex-wrap:wrap}',
      '.eyebrow{font-size:11px;letter-spacing:0.08em;text-transform:uppercase;color:#62626A;margin-bottom:8px}',
      'h1{font-size:26px;font-weight:680;letter-spacing:-0.025em;line-height:1.2}',
      '.subtitle{color:#62626A;font-size:13.5px;margin-top:6px}',
      '.badge-row{display:flex;gap:10px;align-items:center;flex-wrap:wrap}',
      '.pill{display:inline-flex;align-items:center;gap:6px;padding:4px 10px;border:1px solid rgba(10,20,40,0.12);font-size:11.5px;color:#333;background:#fff}',
      '.dot{width:7px;height:7px;border-radius:50%;background:#157F59;display:inline-block}',
      '.controls{display:flex;justify-content:space-between;align-items:center;gap:16px;padding:18px 0;border-bottom:1px solid rgba(10,20,40,0.09);flex-wrap:wrap}',
      '.seg{display:inline-flex;background:rgba(10,20,40,0.05);padding:3px;border-radius:999px;gap:2px;flex-wrap:wrap}',
      '.seg button{border:0;background:transparent;padding:6px 13px;border-radius:999px;font-size:12px;font-weight:500;color:#62626A;cursor:pointer;transition:all 160ms ease}',
      '.seg button:hover{color:#0B0B0C}',
      '.seg button.active{background:#fff;color:#0B0B0C;box-shadow:0 1px 4px rgba(10,20,40,0.12)}',
      '.kpis{display:grid;grid-template-columns:repeat(4,1fr);border-bottom:1px solid rgba(10,20,40,0.09)}',
      '.kpi{padding:22px 20px 22px 0;border-right:1px solid rgba(10,20,40,0.08)}',
      '.kpi:not(:first-child){padding-left:20px}',
      '.kpi:last-child{border-right:0;padding-right:0}',
      '.kpi-label{font-size:11px;color:#62626A;text-transform:uppercase;letter-spacing:0.05em}',
      '.kpi-val{font-size:28px;font-weight:680;letter-spacing:-0.03em;margin-top:6px}',
      '.kpi-delta{font-size:12px;margin-top:4px;color:#157F59}',
      '.kpi-delta.warn{color:#B56A1B}',
      '.grid-2{display:grid;grid-template-columns:1.15fr 0.85fr;gap:32px;padding:28px 0;border-bottom:1px solid rgba(10,20,40,0.09)}',
      'h2{font-size:14px;font-weight:650;letter-spacing:-0.01em;margin-bottom:14px;display:flex;justify-content:space-between;align-items:center}',
      '.bar-list{display:flex;flex-direction:column;gap:14px}',
      '.bar-row{display:flex;flex-direction:column;gap:5px}',
      '.bar-meta{display:flex;justify-content:space-between;font-size:12px;color:#333}',
      '.bar-track{height:10px;background:rgba(10,20,40,0.06);position:relative;overflow:hidden}',
      '.bar-fill{height:100%;background:#0B0B0C;transition:width 320ms cubic-bezier(0.23,1,0.32,1)}',
      '.bar-fill.soft{background:#157F59}',
      '.bar-fill.muted{background:#8A8A93}',
      '.hist{display:flex;align-items:flex-end;gap:6px;height:156px;padding-top:16px;border-bottom:1px solid rgba(10,20,40,0.12)}',
      '.hist-col{flex:1;display:flex;flex-direction:column;align-items:center;gap:6px;height:100%;justify-content:flex-end}',
      '.hist-bar{width:100%;background:#0B0B0C;min-height:4px;transition:height 300ms cubic-bezier(0.23,1,0.32,1),opacity 160ms}',
      '.hist-bar:hover{opacity:0.75}',
      '.hist-lbl{font-size:10px;color:#8A8A93}',
      'table{width:100%;border-collapse:collapse;font-size:12.5px;margin-top:8px}',
      'th,td{text-align:left;padding:10px 12px;border-bottom:1px solid rgba(10,20,40,0.08)}',
      'th{font-size:11px;color:#62626A;font-weight:600;text-transform:uppercase;letter-spacing:0.04em;cursor:pointer;user-select:none}',
      'th:hover{color:#0B0B0C}',
      'tr:hover td{background:rgba(10,20,40,0.02)}',
      '.tag-pass{color:#157F59;font-weight:600}',
      '.tag-warn{color:#B56A1B;font-weight:600}',
      'footer{margin-top:24px;display:flex;justify-content:space-between;font-size:11.5px;color:#8A8A93;flex-wrap:wrap;gap:8px}',
      '@media(max-width:760px){.page{padding:20px 18px 44px}.kpis{grid-template-columns:1fr 1fr}.kpi{border-right:0;border-bottom:1px solid rgba(10,20,40,0.08);padding:14px 0!important}.grid-2{grid-template-columns:1fr;gap:24px}h1{font-size:21px}}',
      '</style>',
      '</head>',
      '<body>',
      '<div class="page">',
      '  <header>',
      '    <div>',
      '      <div class="eyebrow mono">ut-core · Benchmark Report · feat/outbox-hash-lock</div>',
      '      <h1>ACP 暖会话预热与 Noise NK 分片延迟报告</h1>',
      '      <p class="subtitle">240 轮真实端到端采样 · 覆盖 Mac 主席位、VPS 兜底冷启与 1 MiB 哈希锁载荷压测</p>',
      '    </div>',
      '    <div class="badge-row mono">',
      '      <span class="pill"><span class="dot"></span>38/38 单测通过</span>',
      '      <span class="pill">commit 9f4c21a</span>',
      '    </div>',
      '  </header>',
      '  <div class="controls">',
      '    <div class="seg" id="cohort-tabs">',
      '      <button class="active" data-cohort="all">全部节点 (240)</button>',
      '      <button data-cohort="mac">Mac 主席位 · warm (140)</button>',
      '      <button data-cohort="vps">VPS 兜底 · cold→warm (60)</button>',
      '      <button data-cohort="nk">Noise NK 1MiB (40)</button>',
      '    </div>',
      '    <div class="seg" id="mode-tabs">',
      '      <button class="active" data-mode="pct">P50 / P95 / P99 分位</button>',
      '      <button data-mode="delta">冷启 vs 预热对比</button>',
      '    </div>',
      '  </div>',
      '  <section class="kpis" id="kpi-grid"></section>',
      '  <section class="grid-2">',
      '    <div>',
      '      <h2><span id="bars-title">链路分阶段耗时拆解</span><span class="mono" style="font-size:11px;color:#8A8A93" id="bars-unit">ms</span></h2>',
      '      <div class="bar-list" id="bar-list"></div>',
      '    </div>',
      '    <div>',
      '      <h2><span>端到端延迟直方图</span><span class="mono" style="font-size:11px;color:#8A8A93">桶宽 15ms</span></h2>',
      '      <div class="hist" id="hist"></div>',
      '      <p style="font-size:12px;color:#62626A;margin-top:12px" id="hist-note"></p>',
      '    </div>',
      '  </section>',
      '  <section style="padding-top:24px">',
      '    <h2><span>采样明细（点击表头可排序）</span><span class="mono" style="font-size:11px;color:#8A8A93" id="table-count"></span></h2>',
      '    <div style="overflow-x:auto">',
      '      <table>',
      '        <thead><tr>',
      '          <th data-sort="name">场景 / 节点</th>',
      '          <th data-sort="p50">P50 (ms)</th>',
      '          <th data-sort="p95">P95 (ms)</th>',
      '          <th data-sort="p99">P99 (ms)</th>',
      '          <th data-sort="gain">预热收益</th>',
      '          <th>门禁状态</th>',
      '        </tr></thead>',
      '        <tbody id="tbody"></tbody>',
      '      </table>',
      '    </div>',
      '  </section>',
      '  <footer class="mono">',
      '    <span>生成自 ut-bench --json --html · 离线独立网页（零外链 CDN）</span>',
      '    <span>UnTread v0.30 Artifact WebView</span>',
      '  </footer>',
      '</div>',
      '<script>',
      'var DATA={',
      '  all:{kpis:[["P50 首字延迟","18.4 ms","较冷启下降 74%",false],["P95 稳态耗时","42.1 ms","低于 60ms SLA",false],["P99 尾部毛刺","89.6 ms","容器冷启 1 处波动",true],["哈希锁校验","0.38 ms","SHA-256 零回退",false]],bars:[["Noise NK 帧加解密",11,22],["ut-hub 哈希锁原子写",4,9],["ACP warm 进程首包",18,68],["发件箱 Dry-run 预检",24,41]],hist:[18,46,68,52,28,14,8,6],note:"开启常驻暖会话池后，84% 的交互回合稳定落在 15–45 ms 区间；尾部 90 ms 峰值来自 VPS 冷容灾首跳。"},',
      '  mac:{kpis:[["P50 首字延迟","12.2 ms","较冷启下降 81%",false],["P95 稳态耗时","26.8 ms","稳定无抖动",false],["P99 尾部毛刺","44.0 ms","全程绿灯",false],["本地快照耗时","14.6 ms","git write-tree",false]],bars:[["Noise NK 帧加解密",8,14],["ut-hub 哈希锁原子写",3,6],["ACP warm 进程首包",12,58],["发件箱 Dry-run 预检",19,31]],hist:[34,62,29,11,3,1,0,0],note:"MacBook-Studio 主席位在暖会话模式下几乎消除首包抖动，P99 稳定在 44 ms 以内。"},',
      '  vps:{kpis:[["P50 首字延迟","36.5 ms","跨区 RTT 含 19ms",false],["P95 稳态耗时","71.4 ms","冷启首跳收敛中",true],["P99 尾部毛刺","118.2 ms","建议探针阈值 5s",true],["D23 复核同步","22.0 ms","远端 diff 推送",false]],bars:[["Noise NK 帧加解密",19,29],["ut-hub 哈希锁原子写",6,11],["ACP cold→warm 首包",38,142],["发件箱 Dry-run 预检",31,52]],hist:[4,10,18,14,8,4,2,0],note:"VPS 兜底节点冷启首包需拉起 claude-agent-acp 子进程，预热后第 2 轮起回落至 34 ms。"},',
      '  nk:{kpis:[["1MiB 分片中位数","18.0 ms","64 KiB 帧对齐",false],["吞吐带宽","55.4 MB/s","ChaCha20-Poly1305",false],["重放窗口丢包","0 帧","nonce 单调递增",false],["峰值内存占用","6.2 MiB","零额外拷贝",false]],bars:[["分片切割与填充",3,5],["ChaCha20 加密",7,12],["中继转发 RTT",14,18],["对端重组与校验",4,7]],hist:[12,20,6,2,0,0,0,0],note:"Noise NK 1 MiB 载荷压测中，中位数稳定在 18 ms，满足附件/截图流式直传预算。"}',
      '};',
      'var ROWS=[',
      '  {cohort:"mac",name:"Mac · agy warm · 发件箱哈希锁审批",p50:12.2,p95:24.1,p99:38.5,gain:"-81%",ok:true},',
      '  {cohort:"mac",name:"Mac · agy warm · 流式 Markdown 首字",p50:14.0,p95:28.4,p99:44.0,gain:"-77%",ok:true},',
      '  {cohort:"vps",name:"VPS · claude-agent-acp · 容灾冷启首跳",p50:41.8,p95:78.2,p99:118.2,gain:"-54%",ok:false},',
      '  {cohort:"vps",name:"VPS · claude-agent-acp · 预热后稳态",p50:31.2,p95:54.6,p99:72.0,gain:"-66%",ok:true},',
      '  {cohort:"nk",name:"Noise NK · 1 MiB 截图组端到端传输",p50:18.0,p95:29.5,p99:36.2,gain:"-41%",ok:true},',
      '  {cohort:"mac",name:"ut-hub · SQLite WAL 审计封存事务",p50:3.4,p95:6.8,p99:11.2,gain:"-62%",ok:true}',
      '];',
      'var cohort="all",mode="pct",sortKey="p50",sortAsc=true;',
      'function render(){',
      '  var d=DATA[cohort];',
      '  document.getElementById("kpi-grid").innerHTML=d.kpis.map(function(k){',
      '    return "<div class=kpi><div class=kpi-label>"+k[0]+"</div><div class=\\"kpi-val mono\\">"+k[1]+"</div><div class=\\"kpi-delta"+(k[3]?" warn":"")+"\\">"+k[2]+"</div></div>";',
      '  }).join("");',
      '  document.getElementById("bars-title").textContent=mode==="pct"?"链路分阶段耗时拆解（预热态）":"冷启动 vs 预热态对比";',
      '  document.getElementById("bar-list").innerHTML=d.bars.map(function(b){',
      '    var w1=Math.min(100,Math.round(b[1]/1.5));',
      '    var w2=Math.min(100,Math.round(b[2]/1.5));',
      '    if(mode==="pct"){',
      '      return "<div class=bar-row><div class=bar-meta><span>"+b[0]+"</span><span class=mono>"+b[1]+" ms</span></div><div class=bar-track><div class=\\"bar-fill soft\\" style=width:"+w1+"%></div></div></div>";',
      '    }',
      '    return "<div class=bar-row><div class=bar-meta><span>"+b[0]+"</span><span class=mono>预热 "+b[1]+" ms · 冷启 "+b[2]+" ms</span></div><div class=bar-track><div class=\\"bar-fill muted\\" style=\\"width:"+w2+"%;opacity:0.35;position:absolute;top:0;left:0\\"></div><div class=\\"bar-fill\\" style=\\"width:"+w1+"%;position:relative\\"></div></div></div>";',
      '  }).join("");',
      '  var maxH=Math.max.apply(null,d.hist)||1;',
      '  var buckets=["0-15","15-30","30-45","45-60","60-75","75-90","90-105","105+"];',
      '  document.getElementById("hist").innerHTML=d.hist.map(function(v,i){',
      '    var pct=Math.max(3,Math.round((v/maxH)*100));',
      '    return "<div class=hist-col title=\\""+buckets[i]+"ms: "+v+" 次\\"><div class=hist-bar style=height:"+pct+"%></div><span class=\\"hist-lbl mono\\">"+buckets[i]+"</span></div>";',
      '  }).join("");',
      '  document.getElementById("hist-note").textContent=d.note;',
      '  var rows=ROWS.filter(function(r){return cohort==="all"||r.cohort===cohort;}).slice().sort(function(a,b){',
      '    var av=a[sortKey],bv=b[sortKey];',
      '    if(typeof av==="string") return sortAsc?av.localeCompare(bv):bv.localeCompare(av);',
      '    return sortAsc?av-bv:bv-av;',
      '  });',
      '  document.getElementById("table-count").textContent=rows.length+" 条基准场景";',
      '  document.getElementById("tbody").innerHTML=rows.map(function(r){',
      '    return "<tr><td>"+r.name+"</td><td class=mono>"+r.p50.toFixed(1)+"</td><td class=mono>"+r.p95.toFixed(1)+"</td><td class=mono>"+r.p99.toFixed(1)+"</td><td class=\\"mono tag-pass\\">"+r.gain+"</td><td class=\\""+(r.ok?"tag-pass":"tag-warn")+"\\">"+(r.ok?"✓ 通过":"⚠ 关注")+"</td></tr>";',
      '  }).join("");',
      '}',
      'document.getElementById("cohort-tabs").addEventListener("click",function(e){',
      '  var b=e.target.closest("button");if(!b)return;',
      '  cohort=b.getAttribute("data-cohort");',
      '  this.querySelectorAll("button").forEach(function(x){x.classList.toggle("active",x===b);});',
      '  render();',
      '});',
      'document.getElementById("mode-tabs").addEventListener("click",function(e){',
      '  var b=e.target.closest("button");if(!b)return;',
      '  mode=b.getAttribute("data-mode");',
      '  this.querySelectorAll("button").forEach(function(x){x.classList.toggle("active",x===b);});',
      '  render();',
      '});',
      'document.querySelectorAll("th[data-sort]").forEach(function(th){',
      '  th.addEventListener("click",function(){',
      '    var k=th.getAttribute("data-sort");',
      '    if(sortKey===k) sortAsc=!sortAsc; else {sortKey=k;sortAsc=true;}',
      '    render();',
      '  });',
      '});',
      'render();',
      '<\/script>',
      '</body>',
      '</html>'
    ].join('\n');
  }

  function buildProjectPortalHtml() {
    return [
      '<!DOCTYPE html>',
      '<html lang="zh-CN">',
      '<head>',
      '<meta charset="UTF-8">',
      '<meta name="viewport" content="width=device-width, initial-scale=1.0">',
      '<title>UnTread Studio · 项目交付门户草案</title>',
      '<style>',
      '*{box-sizing:border-box;margin:0;padding:0}',
      ':root{--bg:#FBFBFC;--ink:#0B0B0C;--sub:#62626A;--rail:rgba(10,20,40,0.09);--card:#FFFFFF;--soft:#F3F3F5;--ok:#157F59;--warn:#B56A1B}',
      'body.dark{--bg:#0B0B0D;--ink:#F2F2F4;--sub:#8E8E98;--rail:rgba(255,255,255,0.09);--card:#131317;--soft:#1A1A20;--ok:#3EA880;--warn:#D89850}',
      'body{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Display","Inter","PingFang SC",sans-serif;background:var(--bg);color:var(--ink);line-height:1.55;transition:background 180ms,color 180ms}',
      '.mono{font-family:ui-monospace,"SF Mono",Menlo,monospace;font-variant-numeric:tabular-nums}',
      'nav{position:sticky;top:0;z-index:10;background:var(--bg);border-bottom:1px solid var(--rail);padding:0 32px;height:54px;display:flex;align-items:center;justify-content:space-between;gap:16px}',
      '.brand{font-weight:600;font-size:14px;letter-spacing:-0.02em;display:flex;align-items:center;gap:8px}',
      '.nav-tabs{display:flex;gap:4px}',
      '.nav-tabs button{border:0;background:transparent;color:var(--sub);font-size:12.5px;font-weight:500;padding:6px 12px;border-radius:999px;cursor:pointer}',
      '.nav-tabs button.active{background:var(--ink);color:var(--bg)}',
      '.theme-btn{border:1px solid var(--rail);background:var(--card);color:var(--ink);padding:5px 11px;border-radius:999px;font-size:12px;cursor:pointer}',
      '.wrap{max-width:1080px;margin:0 auto;padding:44px 32px 64px}',
      '.hero{display:grid;grid-template-columns:1.25fr 0.75fr;gap:36px;padding-bottom:40px;border-bottom:1px solid var(--rail);align-items:center}',
      '.hero h1{font-size:36px;font-weight:600;letter-spacing:-0.03em;line-height:1.15}',
      '.hero p{margin-top:14px;font-size:14.5px;color:var(--sub);max-width:540px}',
      '.hero-actions{margin-top:22px;display:flex;gap:10px;flex-wrap:wrap}',
      '.btn-primary{background:var(--ink);color:var(--bg);border:0;padding:9px 18px;border-radius:999px;font-size:13px;font-weight:550;cursor:pointer}',
      '.btn-ghost{background:transparent;color:var(--ink);border:1px solid var(--rail);padding:9px 18px;border-radius:999px;font-size:13px;cursor:pointer}',
      '.hero-panel{border:1px solid var(--rail);background:var(--card);padding:20px}',
      '.stat-row{display:flex;justify-content:space-between;padding:10px 0;border-bottom:1px solid var(--rail);font-size:12.5px}',
      '.stat-row:last-child{border-bottom:0}',
      '.cards{display:grid;grid-template-columns:repeat(3,1fr);border-left:1px solid var(--rail);border-top:1px solid var(--rail);margin-top:32px}',
      '.cell{padding:24px;border-right:1px solid var(--rail);border-bottom:1px solid var(--rail);background:var(--bg)}',
      '.cell h3{font-size:15px;font-weight:650;margin:8px 0 6px}',
      '.cell p{font-size:13px;color:var(--sub)}',
      '.section-box{margin-top:32px;border-top:1px solid var(--rail);padding-top:24px}',
      '.node-row{display:flex;justify-content:space-between;align-items:center;padding:14px 0;border-bottom:1px solid var(--rail);gap:12px;flex-wrap:wrap}',
      '.dot{width:8px;height:8px;border-radius:50%;display:inline-block;margin-right:6px}',
      '.dot-ok{background:var(--ok)}.dot-warn{background:var(--warn)}',
      '@media(max-width:740px){nav{padding:0 16px}.wrap{padding:26px 16px 48px}.hero{grid-template-columns:1fr}.hero h1{font-size:26px}.cards{grid-template-columns:1fr}}',
      '</style>',
      '</head>',
      '<body>',
      '<nav>',
      '  <div class="brand"><span>◈</span><span>UnTread Studio Portal</span></div>',
      '  <div class="nav-tabs" id="nav-tabs">',
      '    <button class="active" data-tab="overview">概览 Overview</button>',
      '    <button data-tab="topology">席位拓扑 Topology</button>',
      '    <button data-tab="releases">发布节奏 Releases</button>',
      '  </div>',
      '  <button class="theme-btn" id="theme-toggle">☾ 夜间</button>',
      '</nav>',
      '<main class="wrap">',
      '  <div id="tab-overview">',
      '    <section class="hero">',
      '      <div>',
      '        <div class="mono" style="font-size:11px;color:var(--sub);margin-bottom:10px">RELEASE CANDIDATE · v0.30.0</div>',
      '        <h1>把多代理协同的产物、<br>巡检与审批收在同一块台面。</h1>',
      '        <p>摒弃旧版 4.2 MB 视频首屏，改以 0px 直线网格与可交互实时拓扑呈现：220 ms 完成首帧，双主题零闪烁切换。</p>',
      '        <div class="hero-actions">',
      '          <button class="btn-primary" id="jump-topo">查看节点拓扑 →</button>',
      '          <button class="btn-ghost" id="jump-rel">查看周四发版清单</button>',
      '        </div>',
      '      </div>',
      '      <div class="hero-panel">',
      '        <div class="mono" style="font-size:11px;color:var(--sub);margin-bottom:8px">LIVE BENCHMARK SNAPSHOT</div>',
      '        <div class="stat-row"><span>首屏渲染 LCP</span><strong class="mono" style="color:var(--ok)">220 ms</strong></div>',
      '        <div class="stat-row"><span>页面净体积</span><strong class="mono">48 KB</strong></div>',
      '        <div class="stat-row"><span>布局偏移 CLS</span><strong class="mono">0.01</strong></div>',
      '        <div class="stat-row"><span>端到端加密</span><strong class="mono">Noise NK</strong></div>',
      '      </div>',
      '    </section>',
      '    <section class="cards">',
      '      <div class="cell"><span class="mono" style="font-size:11px;color:var(--sub)">01 / ARTIFACT STAGE</span><h3>活页原生浏览网页与截图</h3><p>完整比例内嵌 WKWebView 渲染，支持自适应 / 桌面 1280 / 手机 390 视口切换与过程截图前后对比。</p></div>',
      '      <div class="cell"><span class="mono" style="font-size:11px;color:var(--sub)">02 / OUTBOX LOCK</span><h3>发件箱 SHA-256 哈希锁</h3><p>所有对外消息默认 queued_unsent，改稿即时重算摘要，亲手确认后以审计封存投递。</p></div>',
      '      <div class="cell"><span class="mono" style="font-size:11px;color:var(--sub)">03 / FAILOVER</span><h3>Mac 优先 + VPS 暖兜底</h3><p>本机离线 60 秒自动接管并推远端，回到工位触发 D23 自动复核，不丢上下文。</p></div>',
      '    </section>',
      '  </div>',
      '  <div id="tab-topology" hidden>',
      '    <h2 style="font-size:22px;letter-spacing:-0.02em">活跃节点与席位拓扑</h2>',
      '    <p style="color:var(--sub);font-size:13.5px;margin-top:6px">实时握手探测状态 · 仅认实测结果，不读静态开关</p>',
      '    <div class="section-box">',
      '      <div class="node-row"><div><strong><span class="dot dot-ok"></span>MacBook-Studio（主席位）</strong><div class="mono" style="font-size:12px;color:var(--sub);margin-top:3px">agy 1.9.4 · 本地 worktree 暖会话池</div></div><span class="mono">RTT 12 ms · epoch 14</span></div>',
      '      <div class="node-row"><div><strong><span class="dot dot-ok"></span>VPS-Hub（常驻主）</strong><div class="mono" style="font-size:12px;color:var(--sub);margin-top:3px">ut-hub v0.30.0-dev+9f4c21a · SQLite WAL</div></div><span class="mono">Uptime 19d 4h</span></div>',
      '      <div class="node-row"><div><strong><span class="dot dot-warn"></span>VPS-Fallback（兜底热备）</strong><div class="mono" style="font-size:12px;color:var(--sub);margin-top:3px">claude-agent-acp 0.4.2 · 离线 60s 接管</div></div><span class="mono">RTT 38 ms · standby</span></div>',
      '    </div>',
      '  </div>',
      '  <div id="tab-releases" hidden>',
      '    <h2 style="font-size:22px;letter-spacing:-0.02em">周四发布窗口门禁清单</h2>',
      '    <p style="color:var(--sub);font-size:13.5px;margin-top:6px">含离线队列重试（PR #142）与桌面端活页舞台升级</p>',
      '    <div class="section-box">',
      '      <div class="node-row"><span>PR #142 · 发件箱 SHA-256 哈希锁与冲突重验</span><strong class="mono" style="color:var(--ok)">38/38 PASS</strong></div>',
      '      <div class="node-row"><span>PR #145 · 过程截图胶片条 + Before/After 幕布</span><strong class="mono" style="color:var(--ok)">QA 4/4 PASS</strong></div>',
      '      <div class="node-row"><span>docs/release-plan.md · 同步周四窗口口径</span><strong class="mono" style="color:var(--warn)">待审批 #ob-1</strong></div>',
      '    </div>',
      '  </div>',
      '</main>',
      '<script>',
      'function switchTab(id){',
      '  ["overview","topology","releases"].forEach(function(k){',
      '    document.getElementById("tab-"+k).hidden=(k!==id);',
      '  });',
      '  document.querySelectorAll("#nav-tabs button").forEach(function(b){',
      '    b.classList.toggle("active",b.getAttribute("data-tab")===id);',
      '  });',
      '}',
      'document.getElementById("nav-tabs").addEventListener("click",function(e){var b=e.target.closest("button");if(b)switchTab(b.getAttribute("data-tab"));});',
      'document.getElementById("jump-topo").addEventListener("click",function(){switchTab("topology");});',
      'document.getElementById("jump-rel").addEventListener("click",function(){switchTab("releases");});',
      'document.getElementById("theme-toggle").addEventListener("click",function(){',
      '  var isDark=document.body.classList.toggle("dark");',
      '  this.textContent=isDark?"☀ 日间":"☾ 夜间";',
      '});',
      '<\/script>',
      '</body>',
      '</html>'
    ].join('\n');
  }

  function buildDailyOverviewHtml() {
    return [
      '<!DOCTYPE html>',
      '<html lang="zh-CN">',
      '<head>',
      '<meta charset="UTF-8">',
      '<meta name="viewport" content="width=device-width, initial-scale=1.0">',
      '<title>UnTread · 晨间跨项目巡检对照页</title>',
      '<style>',
      '*{box-sizing:border-box;margin:0;padding:0}',
      'body{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","PingFang SC",sans-serif;background:#FBFBFC;color:#0B0B0C;padding:32px 36px;line-height:1.6}',
      '.mono{font-family:ui-monospace,"SF Mono",Menlo,monospace}',
      'h1{font-size:24px;font-weight:680;letter-spacing:-0.02em}',
      '.sub{font-size:13px;color:#62626A;margin-top:4px;padding-bottom:18px;border-bottom:1px solid rgba(10,20,40,0.09)}',
      '.grid{display:grid;grid-template-columns:repeat(3,1fr);border-bottom:1px solid rgba(10,20,40,0.09);margin-top:18px}',
      '.col{padding:16px 18px 20px 0;border-right:1px solid rgba(10,20,40,0.08)}',
      '.col:not(:first-child){padding-left:18px}.col:last-child{border-right:0}',
      '.tag{font-size:11px;font-weight:600;color:#157F59}.tag.warn{color:#B56A1B}',
      'ul{margin:10px 0 0 16px;font-size:13px;color:#333}li+li{margin-top:6px}',
      '@media(max-width:720px){.grid{grid-template-columns:1fr}.col{border-right:0;border-bottom:1px solid rgba(10,20,40,0.08);padding:16px 0!important}}',
      '</style>',
      '</head>',
      '<body>',
      '<div class="mono" style="font-size:11px;color:#8A8A93">MORNING PATROL BRIEF · 09:12</div>',
      '<h1>跨项目晨间拍板清单</h1>',
      '<p class="sub">汇总 GitHub、飞书协作群与邮件源 · 12 个项目巡检，仅展示 4 个需关注与研发主线</p>',
      '<div class="grid">',
      '  <div class="col"><div class="mono tag warn">核心交付 · 2 紧急卡点</div><h3 style="margin-top:6px;font-size:15px">华东 B2 回退 & 华南催办</h3><ul><li>华东 B2 线断连 3 次（3h 无人响应），回退回执卡片待发</li><li>华南出库字段映射 5h 无人响应，催办卡片待确认</li><li>两处卡点均由周牧盯办，可一键提醒</li></ul></div>',
      '  <div class="col"><div class="mono tag warn">对外合作 · 1 底线待发</div><h3 style="margin-top:6px;font-size:15px">星海合作备忘录 v2</h3><ul><li>排他 18 个月与违约上限仍超底线</li><li>批注副本（原件未改）与三套退路已就绪</li><li>回复邮件草稿已入发件箱待确认</li></ul></div>',
      '  <div class="col"><div class="mono tag">产品研发 · 主线全绿</div><h3 style="margin-top:6px;font-size:15px">UnTread v0.30 & 移动端</h3><ul><li>PR #397 CI 4/4 全绿，proto-v4 子任务运行中</li><li>移动端审核被拒，唐宁补齐隐私清单待复核</li><li>其余 7 个项目静默推进，无急迫异动</li></ul></div>',
      '</div>',
      '</body>',
      '</html>'
    ].join('\n');
  }

  function buildXinghaiStrategyHtml() {
    return [
      '<!DOCTYPE html>',
      '<html lang="zh-CN">',
      '<head>',
      '<meta charset="UTF-8">',
      '<meta name="viewport" content="width=device-width, initial-scale=1.0">',
      '<title>星海合作战略推演 · 谈判边界与三套方案对照</title>',
      '<style>',
      ':root{--bg:#FBFBFC;--surf:#FFFFFF;--ink:#0B0B0C;--sub:#62626A;--mut:#8A8A93;--rail:rgba(10,20,40,0.09);--ok:#157F59;--warn:#B56A1B;--bad:#C53D3A;--subbg:#F3F3F5}',
      '[data-mode="dark"]{--bg:#0A0A0C;--surf:#121215;--ink:#F2F2F4;--sub:#8E8E98;--mut:#5E5E68;--rail:rgba(255,255,255,0.09);--ok:#3EA880;--warn:#D89850;--bad:#DF6B68;--subbg:#18181C}',
      '*{box-sizing:border-box;margin:0;padding:0}',
      'body{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Text","PingFang SC",sans-serif;background:var(--bg);color:var(--ink);padding:28px 32px 44px;line-height:1.6}',
      '.mono{font-family:ui-monospace,"SF Mono",Menlo,monospace}',
      '.top{display:flex;justify-content:space-between;align-items:flex-end;gap:14px;flex-wrap:wrap;padding-bottom:16px;border-bottom:1px solid var(--rail)}',
      'h1{font-size:21px;font-weight:660;letter-spacing:-0.02em}',
      '.sub{font-size:12.5px;color:var(--sub);margin-top:4px}',
      '.tabs{display:inline-flex;gap:4px;padding:3px;border-radius:999px;background:var(--subbg);border:1px solid var(--rail)}',
      '.tab{border:0;background:transparent;color:var(--sub);padding:5px 12px;border-radius:999px;font-size:12px;cursor:pointer;font-weight:550}',
      '.tab.on{background:var(--surf);color:var(--ink);box-shadow:0 1px 4px rgba(0,0,0,0.08)}',
      '.kpi-row{display:grid;grid-template-columns:repeat(3,1fr);border-bottom:1px solid var(--rail)}',
      '.kpi{padding:16px 14px 16px 0;border-right:1px solid var(--rail)}',
      '.kpi:not(:first-child){padding-left:16px}.kpi:last-child{border-right:0}',
      '.kpi-l{font-size:10.5px;color:var(--mut);text-transform:uppercase;letter-spacing:0.05em}',
      '.kpi-v{font-size:20px;font-weight:660;margin-top:4px;font-variant-numeric:tabular-nums}',
      '.kpi-s{font-size:11.5px;color:var(--sub);margin-top:2px}',
      '.panel{padding:18px 0;border-bottom:1px solid var(--rail)}',
      '.panel h3{font-size:13.5px;font-weight:650;margin-bottom:8px}',
      'table{width:100%;border-collapse:collapse;margin-top:8px;font-size:12.5px}',
      'th,td{text-align:left;padding:9px 8px;border-bottom:1px solid var(--rail);vertical-align:top}',
      'th{font-size:11px;color:var(--mut);font-family:ui-monospace,Menlo,monospace;font-weight:500}',
      '.ok{color:var(--ok);font-weight:600}.warn{color:var(--warn);font-weight:600}.bad{color:var(--bad);font-weight:600}',
      '.quote{border-left:2px solid var(--ink);padding:8px 14px;background:var(--subbg);font-size:13px;margin-top:10px}',
      '@media(max-width:680px){.kpi-row{grid-template-columns:1fr}.kpi{border-right:0;border-bottom:1px solid var(--rail);padding:12px 0!important}}',
      '</style>',
      '</head>',
      '<body>',
      '<div class="top">',
      '  <div>',
      '    <div class="mono" style="font-size:10.5px;color:var(--mut)">STRATEGIC SIMULATION · 对外合作 · 星海备忘录 v2</div>',
      '    <h1>星海合作备忘录 · 谈判边界与三套退路推演</h1>',
      '    <div class="sub">基于 contracts/星海合作备忘录-v2.docx（原件未改动）及 12-08 拍板口径生成</div>',
      '  </div>',
      '  <div style="display:flex;gap:8px;align-items:center;flex-wrap:wrap">',
      '    <div class="tabs" id="plan-tabs">',
      '      <button class="tab on" data-plan="baseline">A · 稳健底线（推荐）</button>',
      '      <button class="tab" data-plan="bridge">B · 里程碑互让</button>',
      '      <button class="tab" data-plan="hold">C · 暂缓签约</button>',
      '    </div>',
      '    <button class="tab" id="theme-btn" style="border:1px solid var(--rail)">☾ 暗色</button>',
      '  </div>',
      '</div>',
      '<div class="kpi-row" id="kpis"></div>',
      '<div class="panel">',
      '  <h3 id="plan-title"></h3>',
      '  <p id="plan-desc" style="font-size:13px;color:var(--sub)"></p>',
      '  <div class="quote" id="plan-script"></div>',
      '</div>',
      '<div class="panel" style="border-bottom:0">',
      '  <h3>关键条款攻防矩阵（5 处批注映射）</h3>',
      '  <table>',
      '    <thead><tr><th>条款</th><th>对方 v2 诉求</th><th>我方底线</th><th>当前方案落点</th></tr></thead>',
      '    <tbody id="matrix-body"></tbody>',
      '  </table>',
      '</div>',
      '<script>',
      'var plans={',
      '  baseline:{kpis:[["排他窗口","6 个月","期满未达里程碑自动解除","ok"],["违约赔付上限","实付金额 100%","取消单方 3 倍惩罚条款","ok"],["既有工具 IP","100% 归己方","附件 A 显式列明既有脚手架","ok"]],title:"方案 A · 稳健底线版（与 12-08 拍板一致）",desc:"守住 6 个月排他与双向对等责任，不接受口头「先签后补协议」。给对方留出续约优先权作为体面台阶。",script:"建议回复口径：「排他期我们这边上限就是 6 个月，但可以加上同等条件下优先续约条款；违约上限按实付费用对等封顶。这两处定下来，其余条款本周就能签。」",rows:[["3.2 排他期","18 个月全行业排他","≤ 6 个月 + 单一细分领域","6 个月 + 优先续约权"],["5.4 违约金","单方 3 倍合同额","双方对等，上限为实付款","实付金额 100% 封顶"],["6.1 验收口径","主观满意即生效","客观清单 + 5 工作日静默通过","附 4 项可量化验收表"],["7.3 知识产权","合作期内全量共有","既有工具链与通用框架排除","附既有成果清单附件 A"],["9.2 保密例外","无审计/合规例外","保留法律强制披露例外","补齐标准合规例外"]]},',
      '  bridge:{kpis:[["排他窗口","6+3 个月","首期 6 个月，达标触发续 3 个月","warn"],["违约赔付上限","实付金额 120%","双向对等，含直接损失","warn"],["既有工具 IP","100% 归己方","仍不可让步的硬底线","ok"]],title:"方案 B · 里程碑阶梯互让版（若对方确有内部审批阻力）",desc:"若陈默反馈其法务无法一次性砍掉 12 个月，可用「6 个月基础期 + 首期交付达标自动延 3 个月」换取违约金对等与首付款提前至 40%。",script:"建议回复口径：「如果贵司内部流程需要更长排他预期，我们可以做成 6+3 阶梯式，但前提是首期达标才触发延长，且首付款比例提到 40%。」",rows:[["3.2 排他期","18 个月全行业排他","≤ 6 个月基础期","6+3 阶梯（绑定首期回款）"],["5.4 违约金","单方 3 倍合同额","双向对等封顶","实付 120% 双向封顶"],["6.1 验收口径","主观满意即生效","客观清单验收","5 工作日未提异议视同通过"],["7.3 知识产权","合作期内全量共有","既有工具排除","附件 A 显式排除（不让步）"],["9.2 保密例外","无例外","标准合规例外","补齐标准例外"]]},',
      '  hold:{kpis:[["排他窗口","0（不签排他）","改签单次试点协议","ok"],["违约赔付上限","按实结算","无长期绑定风险","ok"],["机会成本","低","保留 Q1 其他合作通道","ok"]],title:"方案 C · 暂缓备忘录、转单次轻试点（退路）",desc:"若对方坚持 18 个月排他且拒绝改动单方 3 倍赔付，则果断撤出排他备忘录，提议先签 4 周无排他小试点，用交付建立信任后再谈框架。",script:"建议回复口径：「既然排他期和违约上限一时对齐不了，不如先跳过框架备忘录，我们直接签个 4 周的小试点，跑完看效果再谈长期绑定。」",rows:[["3.2 排他期","18 个月","拒绝长期锁死","转为无排他 4 周试点"],["5.4 违约金","单方 3 倍","拒绝不对称风险","按阶段实结，无惩罚条款"],["6.1 验收口径","主观满意","试点交付清单","1 页纸试点验收标准"],["7.3 知识产权","共有","己方保留","试点产出仅授使用权"],["9.2 保密例外","无","标准双向 NDA","独立签署简化版 NDA"]]}',
      '};',
      'var cur="baseline";',
      'function draw(){var p=plans[cur];document.getElementById("kpis").innerHTML=p.kpis.map(function(k){return "<div class=\\"kpi\\"><div class=\\"kpi-l mono\\">"+k[0]+"</div><div class=\\"kpi-v "+k[3]+"\\">"+k[1]+"</div><div class=\\"kpi-s\\">"+k[2]+"</div></div>";}).join("");document.getElementById("plan-title").textContent=p.title;document.getElementById("plan-desc").textContent=p.desc;document.getElementById("plan-script").textContent=p.script;document.getElementById("matrix-body").innerHTML=p.rows.map(function(r){return "<tr><td class=\\"mono\\" style=\\"font-weight:600\\">"+r[0]+"</td><td>"+r[1]+"</td><td>"+r[2]+"</td><td class=\\"ok\\">"+r[3]+"</td></tr>";}).join("");}',
      'document.getElementById("plan-tabs").addEventListener("click",function(e){var b=e.target.closest("[data-plan]");if(!b)return;cur=b.getAttribute("data-plan");Array.prototype.forEach.call(document.querySelectorAll("[data-plan]"),function(el){el.classList.toggle("on",el===b);});draw();});',
      'document.getElementById("theme-btn").addEventListener("click",function(){var d=document.documentElement.getAttribute("data-mode")==="dark";document.documentElement.setAttribute("data-mode",d?"light":"dark");this.textContent=d?"☾ 暗色":"☀ 日间";});',
      'draw();',
      '</script>',
      '</body>',
      '</html>'
    ].join('\n');
  }

  // ==========================================================================
  // Model + Effort Presets & Deterministic Offline Local Hexagram Engine
  // ==========================================================================

  var MODEL_PRESETS = [
    {
      group: 'agy (Antigravity)',
      items: [
        { id: 'agy:carbon-high', agent: 'agy', label: 'agy · Gemini 4 Carbon (High)', short: 'Carbon High' },
        { id: 'agy:neon-high', agent: 'agy', label: 'agy · Gemini 4 Neon (High)', short: 'Neon High' },
        { id: 'agy:neon-low', agent: 'agy', label: 'agy · Gemini 4 Neon (Low)', short: 'Neon Low' },
        { id: 'agy:hydrogen-low', agent: 'agy', label: 'agy · Gemini 4 Hydrogen (Low)', short: 'Hydrogen Low' }
      ]
    },
    {
      group: 'claude (Claude Code)',
      items: [
        { id: 'claude:opus-5.5', agent: 'claude-agent-acp', label: 'claude · Opus 5.5', short: 'Opus 5.5' },
        { id: 'claude:haiku-5.5', agent: 'claude-agent-acp', label: 'claude · Haiku 5.5', short: 'Haiku 5.5' }
      ]
    }
  ];

  function getModelPreset(modelId) {
    for (var g = 0; g < MODEL_PRESETS.length; g++) {
      var items = MODEL_PRESETS[g].items;
      for (var i = 0; i < items.length; i++) {
        if (items[i].id === modelId) return items[i];
      }
    }
    return MODEL_PRESETS[0].items[0];
  }

  var CAST_POOL = [
    {
      mainHex: '风天小畜（巽宫）',
      changedHex: '风泽中孚（艮宫）',
      ganzhi: '丙午年 庚子月 戊申日 戌时（寅卯空）',
      lines: [
        { pos: '上爻', beast: '白虎', hidden: '', mainText: '兄弟 辛卯木', yinYang: 'yang', move: '', shiYing: '', changedText: '兄弟 辛卯木' },
        { pos: '五爻', beast: '螣蛇', hidden: '', mainText: '子孙 辛巳火', yinYang: 'yang', move: '', shiYing: '', changedText: '子孙 辛巳火' },
        { pos: '四爻', beast: '勾陈', hidden: '', mainText: '妻财 辛未土', yinYang: 'yin', move: '', shiYing: '应', changedText: '妻财 辛未土' },
        { pos: '三爻', beast: '朱雀', hidden: '官鬼 辛酉金', mainText: '妻财 甲辰土', yinYang: 'yang', move: '○', shiYing: '', changedText: '妻财 丁丑土' },
        { pos: '二爻', beast: '青龙', hidden: '', mainText: '兄弟 甲寅木', yinYang: 'yang', move: '', shiYing: '', changedText: '兄弟 丁卯木' },
        { pos: '初爻', beast: '玄武', hidden: '', mainText: '父母 甲子水', yinYang: 'yang', move: '', shiYing: '世', changedText: '父母 丁巳火' }
      ],
      reading: '《小畜》之《中孚》：密云不雨、小有蓄积而后诚意相通。三爻妻财发动，提示此事眼下适合「先理顺小节、把书面口径落稳」，不宜急着一步到位求大成；待条件齐备再推进，反而更省力。',
      factView: '仅从当前掌握的事实看：关键变量仍在外部反馈与约束澄清阶段。先用最小成本验证一个明确的小节点，比一次性压重注更稳妥。',
      notices: [
        '先收口手里能控的一两处细节，不急于逼对方立刻给终局表态',
        '留意书面表达是否留白过多，把边界说清即可、不必说满'
      ],
      revisitAt: '3 天后 · 下次关键进展节点回看'
    },
    {
      mainHex: '山泽损（艮宫）',
      changedHex: '山天大畜（艮宫）',
      ganzhi: '丙午年 庚子月 戊申日 戌时（寅卯空）',
      lines: [
        { pos: '上爻', beast: '白虎', hidden: '', mainText: '官鬼 丙寅木', yinYang: 'yang', move: '', shiYing: '应', changedText: '官鬼 丙寅木' },
        { pos: '五爻', beast: '螣蛇', hidden: '', mainText: '妻财 丙子水', yinYang: 'yin', move: '', shiYing: '', changedText: '妻财 丙子水' },
        { pos: '四爻', beast: '勾陈', hidden: '', mainText: '兄弟 丙戌土', yinYang: 'yin', move: '', shiYing: '', changedText: '兄弟 丙戌土' },
        { pos: '三爻', beast: '朱雀', hidden: '子孙 丙申金', mainText: '兄弟 丁丑土', yinYang: 'yin', move: '×', shiYing: '世', changedText: '兄弟 甲辰土' },
        { pos: '二爻', beast: '青龙', hidden: '', mainText: '官鬼 丁卯木', yinYang: 'yang', move: '', shiYing: '', changedText: '官鬼 甲寅木' },
        { pos: '初爻', beast: '玄武', hidden: '', mainText: '父母 丁巳火', yinYang: 'yang', move: '', shiYing: '', changedText: '父母 甲子水' }
      ],
      reading: '《损》之《大畜》：先减法而后成蓄。世爻在三发动化进，说明此刻真正卡住的往往不是「做得不够多」，而是「背了太多顺手接下的分支」。先砍掉一项次要执念，主线自然蓄起力道。',
      factView: '仅从事实面看：当前并行线程偏多，注意力被分散在细枝末节。先明确哪一件事本周必须收口，其余显式暂缓，成功率最高。',
      notices: [
        '做决定前问一句：这件事里有没有哪部分其实是多余的负担，可以主动减掉？',
        '留意「想两头都照顾到」的惯性，适当取舍反而松快'
      ],
      revisitAt: '本周日 19:30 周复盘回看'
    },
    {
      mainHex: '火水未济（离宫）',
      changedHex: '火山旅（离宫）',
      ganzhi: '丙午年 庚子月 戊申日 戌时（寅卯空）',
      lines: [
        { pos: '上爻', beast: '白虎', hidden: '', mainText: '兄弟 己巳火', yinYang: 'yang', move: '', shiYing: '应', changedText: '兄弟 己巳火' },
        { pos: '五爻', beast: '螣蛇', hidden: '', mainText: '子孙 己未土', yinYang: 'yin', move: '', shiYing: '', changedText: '子孙 己未土' },
        { pos: '四爻', beast: '勾陈', hidden: '', mainText: '妻财 己酉金', yinYang: 'yang', move: '', shiYing: '', changedText: '妻财 己酉金' },
        { pos: '三爻', beast: '朱雀', hidden: '官鬼 己亥水', mainText: '兄弟 戊午火', yinYang: 'yin', move: '', shiYing: '世', changedText: '兄弟 丙申金' },
        { pos: '二爻', beast: '青龙', hidden: '', mainText: '子孙 戊辰土', yinYang: 'yang', move: '○', shiYing: '', changedText: '子孙 丙午火' },
        { pos: '初爻', beast: '玄武', hidden: '', mainText: '父母 戊寅木', yinYang: 'yin', move: '', shiYing: '', changedText: '父母 丙辰土' }
      ],
      reading: '《未济》之《旅》：小狐汔济，临门一脚最忌大意。二爻子孙动而回生，表示核心方案本身站得住，但外部环境仍有流动感，需留出核验缓冲，不要在最后一步凭感觉跳过检查。',
      factView: '仅从事实面看：事情已走到尾声，真正的风险不在大方向，而在收口时的细节疏漏与边界未对齐。按清单逐项确认即可。',
      notices: [
        '临近收尾时放慢半拍，对照原始约定核对一遍再签出',
        '保留一份轻量退路，心态会比押注单一路径从容得多'
      ],
      revisitAt: '事项收口时回看'
    }
  ];

  function castLocalHexagram(question, mode) {
    var cleanQ = String(question || '').trim();
    var h = sha256Hex('ut-local-lens|' + mode + '|' + cleanQ + '|2026-12-10');
    var idx = parseInt(h.slice(0, 4), 16) % CAST_POOL.length;
    var tpl = CAST_POOL[idx];
    var nowStr = '12-10 刚刚';
    if (mode === 'ziwei') {
      return {
        id: 'rd-cast-' + Date.now(),
        lens: 'ziwei',
        badge: '紫微参看 · 刚起',
        title: cleanQ.slice(0, 18) + (cleanQ.length > 18 ? '…' : ''),
        date: nowStr,
        horizon: null,
        period: '2026-12',
        question: cleanQ,
        ganzhi: '虚构示例命盘（水二局）· 庚子流月 · 断网脚本排盘',
        mainHex: '紫微流月参看 · 命迁天同巨门',
        changedHex: '官禄天机 · 财帛太阴',
        frozenHash: h.slice(0, 16),
        engine: '本机确定性脚本 + offline_llm（零联网）',
        palaces: [
          { palace: '流月命宫（子）', stars: '天同化禄 · 禄存', note: '主缓中求稳，适合把合作边界谈温和而清楚，不宜硬碰硬。' },
          { palace: '流月官禄（辰）', stars: '天机 · 左辅', note: '方案多变动，先收敛成一个主版本再对外，避免来回改口。' },
          { palace: '流月迁移（午）', stars: '巨门 · 陀罗', note: '对外沟通易生字面误解，书面条文务必写明前提与截止日。' },
          { palace: '流月疾厄（未）', stars: '廉贞 · 贪狼', note: '晚间思虑偏多，23:00 后尽量不做重大拍板。' }
        ],
        reading: '本机断网流月参看：针对「' + cleanQ + '」，本月气口落在天同化禄对巨门——意思是「话不必说狠，但条文必须说准」。以温和态度守住硬边界，反而更容易让对方接住。',
        factView: '仅基于事实：先明确此事里不可退让的 1–2 条硬条件，其余弹性留作谈判缓冲。',
        notices: [
          '书面措辞避免歧义词，把日期、比例与退出条件写明',
          '晚间情绪或疲惫上来时暂缓发出，隔天上午再过目一遍'
        ],
        revisitAt: '7 天后或此事收尾时回看',
        revisits: []
      };
    }
    return {
      id: 'rd-cast-' + Date.now(),
      lens: 'liuyao',
      badge: '六爻起卦 · 刚起',
      title: cleanQ.slice(0, 18) + (cleanQ.length > 18 ? '…' : ''),
      date: nowStr,
      horizon: null,
      period: null,
      question: cleanQ,
      ganzhi: tpl.ganzhi,
      mainHex: tpl.mainHex,
      changedHex: tpl.changedHex,
      frozenHash: h.slice(0, 16),
      engine: '本机确定性脚本 + offline_llm（零联网）',
      lines: tpl.lines,
      reading: tpl.reading,
      factView: tpl.factView,
      notices: tpl.notices,
      revisitAt: tpl.revisitAt,
      revisits: []
    };
  }

  // ==========================================================================
  // High-Craft Offline Inline SVG Process Screenshots (1280x800 crisp captures)
  // ==========================================================================

  function svgShotWrapper(bg, content) {
    return (
      '<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 1280 800" width="1280" height="800" style="display:block;width:100%;height:auto;background:' + bg + '">' +
        '<defs>' +
          '<linearGradient id="g-shine" x1="0" y1="0" x2="0" y2="1">' +
            '<stop offset="0%" stop-color="#ffffff" stop-opacity="0.72"/>' +
            '<stop offset="100%" stop-color="#ffffff" stop-opacity="0.18"/>' +
          '</linearGradient>' +
        '</defs>' +
        content +
      '</svg>'
    );
  }

  function buildShotStep1Svg() {
    // Step 1: 14:02 配对向导初始态 (Before — intentional unverified state, pending hash & unaligned offset)
    return svgShotWrapper('#FBFBFC',
      // Window top bar
      '<rect x="0" y="0" width="1280" height="44" fill="#F3F3F5"/>' +
      '<line x1="0" y1="44" x2="1280" y2="44" stroke="#E2E4E9" stroke-width="1"/>' +
      '<circle cx="24" cy="22" r="6" fill="#D5D7DD"/>' +
      '<circle cx="44" cy="22" r="6" fill="#D5D7DD"/>' +
      '<circle cx="64" cy="22" r="6" fill="#D5D7DD"/>' +
      '<text x="640" y="27" text-anchor="middle" font-family="ui-monospace,SF Mono,Menlo,monospace" font-size="13" fill="#62626A">UnTread Desktop · Noise NK 设备配对向导（初始态 · 未校验）</text>' +
      // Left sidebar skeleton
      '<rect x="0" y="44" width="248" height="756" fill="#FBFBFC"/>' +
      '<line x1="248" y1="44" x2="248" y2="800" stroke="#E2E4E9" stroke-width="1"/>' +
      '<text x="24" y="84" font-family="-apple-system,sans-serif" font-size="15" font-weight="600" fill="#0B0B0C">UnTread</text>' +
      '<rect x="16" y="106" width="216" height="32" rx="4" fill="#EFEFF2"/>' +
      '<text x="28" y="126" font-family="ui-monospace,monospace" font-size="12" fill="#8A8A93">搜索或跳转… ⌘K</text>' +
      '<text x="24" y="172" font-family="-apple-system,sans-serif" font-size="13" fill="#62626A">◎ 主对话</text>' +
      '<text x="24" y="204" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#B56A1B">● 等你处理 (5)</text>' +
      '<line x1="0" y1="226" x2="248" y2="226" stroke="#E8E9EE" stroke-width="1"/>' +
      '<text x="24" y="256" font-family="ui-monospace,monospace" font-size="11" fill="#8A8A93">PROJECTS</text>' +
      '<text x="24" y="286" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#0B0B0C">▾ ut-core</text>' +
      '<rect x="28" y="298" width="204" height="30" fill="#F0F1F4"/>' +
      '<rect x="28" y="298" width="2" height="30" fill="#0B0B0C"/>' +
      '<text x="42" y="317" font-family="-apple-system,sans-serif" font-size="12.5" fill="#0B0B0C">发件箱哈希锁与冲突重验</text>' +
      // Main Pairing Wizard Area (Before state — warning banner + unverified pairing code)
      '<text x="304" y="108" font-family="ui-monospace,monospace" font-size="12" fill="#B56A1B">STEP 1 · INITIAL CAPTURE · 14:02:11</text>' +
      '<text x="304" y="146" font-family="-apple-system,sans-serif" font-size="28" font-weight="700" fill="#0B0B0C">配对常驻主节点 · 握手待建立</text>' +
      '<text x="304" y="176" font-family="-apple-system,sans-serif" font-size="14" fill="#62626A">当前桌面端尚未完成 Noise NK 公钥交换，发件箱哈希锁处于待预检状态</text>' +
      // Warning rule
      '<rect x="304" y="204" width="916" height="64" fill="#FDF7EE" stroke="#EBD5B3" stroke-width="1"/>' +
      '<rect x="304" y="204" width="3" height="64" fill="#B56A1B"/>' +
      '<text x="326" y="232" font-family="-apple-system,sans-serif" font-size="14" font-weight="600" fill="#945210">⚠ 检出 2 项初始异常：发件箱缺少 SHA-256 锁定条 · 设备版本 7b10e88 落后主节点</text>' +
      '<text x="326" y="254" font-family="ui-monospace,monospace" font-size="12" fill="#8A6338">hub_id=hub-94a7-c2e1  |  local_ver=7b10e88  |  preflight=NONE</text>' +
      // Two columns hairline box
      '<rect x="304" y="296" width="444" height="356" fill="#FFFFFF" stroke="#E2E4E9" stroke-width="1"/>' +
      '<text x="332" y="334" font-family="ui-monospace,monospace" font-size="11.5" fill="#8A8A93">PAIRING TOKEN (UNVERIFIED)</text>' +
      '<rect x="332" y="356" width="388" height="64" fill="#F6F6F8" stroke="#D9DCE3" stroke-dasharray="4 4"/>' +
      '<text x="526" y="396" text-anchor="middle" font-family="ui-monospace,monospace" font-size="22" font-weight="700" fill="#62626A">UT-49A2-WAIT</text>' +
      '<text x="332" y="454" font-family="-apple-system,sans-serif" font-size="13" fill="#62626A">• 私钥保管：macOS Keychain（待写入）</text>' +
      '<text x="332" y="484" font-family="-apple-system,sans-serif" font-size="13" fill="#62626A">• 中继通道：尚未握手</text>' +
      '<text x="332" y="514" font-family="-apple-system,sans-serif" font-size="13" fill="#B56A1B">• 对齐检查：Desktop 落后 1 个补丁提交</text>' +
      '<rect x="332" y="576" width="184" height="38" rx="19" fill="#0B0B0C"/>' +
      '<text x="424" y="600" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#FFFFFF">开始握手探测 →</text>' +
      // Right checklist panel
      '<rect x="776" y="296" width="444" height="356" fill="#FFFFFF" stroke="#E2E4E9" stroke-width="1"/>' +
      '<text x="804" y="334" font-family="ui-monospace,monospace" font-size="11.5" fill="#8A8A93">QA PRE-FLIGHT CHECKS (1 / 4)</text>' +
      '<line x1="804" y1="352" x2="1192" y2="352" stroke="#ECEEF2"/>' +
      '<text x="804" y="388" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">✓ 1. 0px Hairline 网格边界对齐</text>' +
      '<text x="804" y="430" font-family="ui-monospace,monospace" font-size="13" fill="#B56A1B">○ 2. 发件箱 SHA-256 哈希锁重算</text>' +
      '<text x="804" y="472" font-family="ui-monospace,monospace" font-size="13" fill="#B56A1B">○ 3. 暗色模式 AA 对比度校验</text>' +
      '<text x="804" y="514" font-family="ui-monospace,monospace" font-size="13" fill="#B56A1B">○ 4. 终态预检绿灯与版本对齐</text>' +
      // QA annotation callout
      '<rect x="304" y="684" width="916" height="68" fill="#F3F3F5" stroke="#E2E4E9"/>' +
      '<text x="328" y="714" font-family="ui-monospace,monospace" font-size="12" font-weight="600" fill="#0B0B0C">ego-browser · screenshot #1 · viewport 1280×800 · 0 console errors</text>' +
      '<text x="328" y="736" font-family="-apple-system,sans-serif" font-size="12.5" fill="#62626A">基准截帧已入档：作为 Before/After 对比基线（待验证哈希锁与夜间对比度修复）</text>'
    );
  }

  function buildShotStep2Svg() {
    // Step 2: 14:03 发件箱草稿哈希锁校验
    return svgShotWrapper('#FBFBFC',
      '<rect x="0" y="0" width="1280" height="44" fill="#F3F3F5"/>' +
      '<line x1="0" y1="44" x2="1280" y2="44" stroke="#E2E4E9" stroke-width="1"/>' +
      '<circle cx="24" cy="22" r="6" fill="#D5D7DD"/><circle cx="44" cy="22" r="6" fill="#D5D7DD"/><circle cx="64" cy="22" r="6" fill="#D5D7DD"/>' +
      '<text x="640" y="27" text-anchor="middle" font-family="ui-monospace,monospace" font-size="13" fill="#62626A">UnTread Desktop · 发件箱草稿 #ob-1 · SHA-256 哈希锁校验中</text>' +
      // Header bar
      '<text x="64" y="102" font-family="ui-monospace,monospace" font-size="12" fill="#B56A1B">● 底线 1 · as: owner（以我名义） · 飞书群 核心引擎协作群 · queued_unsent</text>' +
      '<text x="64" y="140" font-family="-apple-system,sans-serif" font-size="26" font-weight="700" fill="#0B0B0C">同步周四带离线重试发布口径</text>' +
      '<line x1="64" y1="164" x2="1216" y2="164" stroke="#E2E4E9"/>' +
      // Draft editor box with left hairline accent
      '<rect x="64" y="192" width="760" height="172" fill="#FFFFFF" stroke="#E2E4E9"/>' +
      '<rect x="64" y="192" width="3" height="172" fill="#0B0B0C"/>' +
      '<text x="90" y="226" font-family="ui-monospace,monospace" font-size="11.5" fill="#8A8A93">DRAFT BODY · v2 · LIVE EDITED</text>' +
      '<text x="90" y="264" font-family="-apple-system,sans-serif" font-size="16" fill="#0B0B0C">周四发布确认带上离线队列重试（PR #142 今晚合入），</text>' +
      '<text x="90" y="294" font-family="-apple-system,sans-serif" font-size="16" fill="#0B0B0C">docs/release-plan.md 同步更新为周四窗口；</text>' +
      '<text x="90" y="324" font-family="-apple-system,sans-serif" font-size="16" fill="#0B0B0C">如今晚回归有异常再顺延。</text>' +
      // SHA-256 Live Hash Highlight
      '<rect x="64" y="388" width="760" height="86" fill="#EFF8F4" stroke="#BCE0D1"/>' +
      '<rect x="64" y="388" width="3" height="86" fill="#157F59"/>' +
      '<text x="90" y="420" font-family="ui-monospace,monospace" font-size="13.5" font-weight="700" fill="#125E43">✓ DRY-RUN 预检通过 · SHA-256 内容哈希已锁定</text>' +
      '<text x="90" y="448" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">sha256: 8f3d9a1c44b2e701  |  expected_version: v2  |  zero_internal_ids: OK</text>' +
      // Direct confirm button preview
      '<rect x="64" y="508" width="280" height="46" rx="8" fill="#171717"/>' +
      '<text x="204" y="536" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="13.5" font-weight="500" fill="#FFFFFF">↑ 以本人名义批准发出</text>' +
      '<rect x="358" y="508" width="84" height="46" rx="8" fill="#FFFFFF" stroke="#D5D8DF"/>' +
      '<text x="400" y="536" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="13" font-weight="500" fill="#3F3F46">预检</text>' +
      // Right inspection column
      '<rect x="856" y="192" width="360" height="370" fill="#FFFFFF" stroke="#E2E4E9"/>' +
      '<text x="884" y="228" font-family="ui-monospace,monospace" font-size="11.5" fill="#8A8A93">HASH-LOCK ASSERTION LOG</text>' +
      '<line x1="884" y1="244" x2="1188" y2="244" stroke="#ECEEF2"/>' +
      '<text x="884" y="278" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">[PASS] 改稿触发 preflight_passed=false</text>' +
      '<text x="884" y="312" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">[PASS] 摘要即时重算 0.38ms</text>' +
      '<text x="884" y="346" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">[PASS] 版本冲突返回 HashLockMismatch</text>' +
      '<text x="884" y="380" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">[PASS] 正文无内部 ou_/oc_ 泄漏</text>' +
      '<text x="884" y="414" font-family="ui-monospace,monospace" font-size="12" fill="#62626A">[INFO] 直接确认发送，哈希不匹配即拒发</text>' +
      '<rect x="884" y="454" width="304" height="78" fill="#F6F6F8"/>' +
      '<text x="900" y="482" font-family="ui-monospace,monospace" font-size="11.5" fill="#0B0B0C">cargo test -p ut-hub outbox</text>' +
      '<text x="900" y="508" font-family="ui-monospace,monospace" font-size="11.5" fill="#157F59">ok. 38 passed; 0 failed (1.42s)</text>' +
      // Footer capture trace
      '<rect x="64" y="684" width="1152" height="68" fill="#F3F3F5" stroke="#E2E4E9"/>' +
      '<text x="88" y="714" font-family="ui-monospace,monospace" font-size="12" font-weight="600" fill="#0B0B0C">ego-browser · screenshot #2 · 14:03:24 · 发件箱草稿哈希锁校验</text>' +
      '<text x="88" y="736" font-family="-apple-system,sans-serif" font-size="12.5" fill="#62626A">验证草稿编辑后哈希指纹同步刷新、Dry-run 预检绿灯及直接确认发出可用</text>'
    );
  }

  function buildShotStep3Svg() {
    // Step 3: 14:04 夜间模式对比度回归 (Dark mode audit!)
    return svgShotWrapper('#0A0A0C',
      '<rect x="0" y="0" width="1280" height="44" fill="#121215"/>' +
      '<line x1="0" y1="44" x2="1280" y2="44" stroke="rgba(255,255,255,0.09)" stroke-width="1"/>' +
      '<circle cx="24" cy="22" r="6" fill="#2A2A32"/><circle cx="44" cy="22" r="6" fill="#2A2A32"/><circle cx="64" cy="22" r="6" fill="#2A2A32"/>' +
      '<text x="640" y="27" text-anchor="middle" font-family="ui-monospace,monospace" font-size="13" fill="#8E8E98">UnTread Desktop · Dark Mode WCAG Contrast &amp; Specular Glass Audit</text>' +
      // Dark split layout preview
      '<line x1="248" y1="44" x2="248" y2="800" stroke="rgba(255,255,255,0.08)" stroke-width="1"/>' +
      '<line x1="688" y1="44" x2="688" y2="660" stroke="rgba(255,255,255,0.08)" stroke-width="1"/>' +
      '<text x="28" y="88" font-family="-apple-system,sans-serif" font-size="15" font-weight="650" fill="#F2F2F4">UnTread</text>' +
      '<text x="28" y="136" font-family="ui-monospace,monospace" font-size="12" fill="#3EA880">● Mac · agy · warm</text>' +
      '<rect x="16" y="162" width="216" height="32" fill="#18181C"/>' +
      '<rect x="16" y="162" width="2" height="32" fill="#F2F2F4"/>' +
      '<text x="30" y="182" font-family="-apple-system,sans-serif" font-size="12.5" fill="#F2F2F4">发件箱哈希锁与冲突重验</text>' +
      // Center conversation dark
      '<text x="284" y="96" font-family="ui-monospace,monospace" font-size="11.5" fill="#3EA880">CONTRAST AUDIT · DARK GRAPHITE</text>' +
      '<text x="284" y="132" font-family="-apple-system,sans-serif" font-size="22" font-weight="650" fill="#F2F2F4">夜间模式对比度与微光检视</text>' +
      '<rect x="284" y="162" width="368" height="94" fill="#121215" stroke="rgba(255,255,255,0.12)"/>' +
      '<text x="306" y="196" font-family="-apple-system,sans-serif" font-size="14" font-weight="600" fill="#F2F2F4">主正文 #F2F2F4 on #0A0A0C</text>' +
      '<text x="306" y="224" font-family="ui-monospace,monospace" font-size="13" fill="#3EA880">Contrast Ratio 17.6 : 1 · WCAG AAA PASS</text>' +
      '<rect x="284" y="276" width="368" height="94" fill="#121215" stroke="rgba(255,255,255,0.12)"/>' +
      '<text x="306" y="310" font-family="-apple-system,sans-serif" font-size="14" font-weight="600" fill="#8E8E98">次级说明 #8E8E98 on #0A0A0C</text>' +
      '<text x="306" y="338" font-family="ui-monospace,monospace" font-size="13" fill="#3EA880">Contrast Ratio 6.1 : 1 · WCAG AA PASS</text>' +
      // Floating glass composer specimen
      '<rect x="284" y="508" width="368" height="106" rx="22" fill="#18181E" stroke="rgba(255,255,255,0.20)"/>' +
      '<line x1="306" y1="509" x2="630" y2="509" stroke="rgba(255,255,255,0.34)" stroke-width="1"/>' +
      '<text x="306" y="544" font-family="-apple-system,sans-serif" font-size="13" fill="#8E8E98">Liquid Glass 悬浮输入框 · 顶边 22% 镜面高光</text>' +
      '<rect x="556" y="568" width="76" height="28" rx="14" fill="#F2F2F4"/>' +
      '<text x="594" y="586" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="12" font-weight="600" fill="#0A0A0C">发送 ↵</text>' +
      // Right stage dark preview
      '<text x="724" y="96" font-family="ui-monospace,monospace" font-size="11.5" fill="#8E8E98">STAGE WEBVIEW &amp; HAIRLINE GRID</text>' +
      '<rect x="724" y="122" width="500" height="492" fill="#121215" stroke="rgba(255,255,255,0.10)"/>' +
      '<text x="752" y="164" font-family="ui-monospace,monospace" font-size="13" fill="#F2F2F4">0px Hairline Grid Audit</text>' +
      '<text x="752" y="206" font-family="ui-monospace,monospace" font-size="12.5" fill="#3EA880">✓ 交点装饰元素 = 0（纯直线 0px 网格）</text>' +
      '<text x="752" y="242" font-family="ui-monospace,monospace" font-size="12.5" fill="#3EA880">✓ --rail 1px 直线分割清晰无锯齿</text>' +
      '<text x="752" y="278" font-family="ui-monospace,monospace" font-size="12.5" fill="#3EA880">✓ GlassTabs 透镜高亮边界可见</text>' +
      '<text x="752" y="314" font-family="ui-monospace,monospace" font-size="12.5" fill="#3EA880">✓ 暗色主按钮顶边微光 6% 对齐</text>' +
      '<rect x="752" y="354" width="444" height="220" fill="#0A0A0C" stroke="rgba(255,255,255,0.08)"/>' +
      '<rect x="780" y="514" width="46" height="42" fill="#3EA880"/>' +
      '<rect x="844" y="468" width="46" height="88" fill="#3EA880"/>' +
      '<rect x="908" y="418" width="46" height="138" fill="#F2F2F4"/>' +
      '<rect x="972" y="446" width="46" height="110" fill="#8E8E98"/>' +
      '<rect x="1036" y="488" width="46" height="68" fill="#5E5E68"/>' +
      '<rect x="1100" y="522" width="46" height="34" fill="#3A3A44"/>' +
      '<text x="780" y="388" font-family="ui-monospace,monospace" font-size="12" fill="#8E8E98">LATENCY SPECTRUM · DARK PREVIEW</text>' +
      // Footer
      '<rect x="284" y="684" width="940" height="68" fill="#121215" stroke="rgba(255,255,255,0.09)"/>' +
      '<text x="308" y="714" font-family="ui-monospace,monospace" font-size="12" font-weight="600" fill="#F2F2F4">ego-browser · screenshot #3 · 14:04:08 · 夜间模式对比度回归</text>' +
      '<text x="308" y="736" font-family="-apple-system,sans-serif" font-size="12.5" fill="#8E8E98">全部文字与玻璃悬浮控件均通过 WCAG AA/AAA 对比度校验，无铆钉噪点</text>'
    );
  }

  function buildShotStep4Svg() {
    // Step 4: 14:05 预检通过终态快照 (After — clean green final state contrasting sharply with Step 1!)
    return svgShotWrapper('#FBFBFC',
      '<rect x="0" y="0" width="1280" height="44" fill="#F3F3F5"/>' +
      '<line x1="0" y1="44" x2="1280" y2="44" stroke="#E2E4E9" stroke-width="1"/>' +
      '<circle cx="24" cy="22" r="6" fill="#157F59"/><circle cx="44" cy="22" r="6" fill="#D5D7DD"/><circle cx="64" cy="22" r="6" fill="#D5D7DD"/>' +
      '<text x="640" y="27" text-anchor="middle" font-family="ui-monospace,monospace" font-size="13" fill="#0B0B0C">UnTread Desktop · 终态预检全绿快照（Noise NK 已对齐 · SHA-256 封存）</text>' +
      // Sidebar
      '<rect x="0" y="44" width="248" height="756" fill="#FBFBFC"/>' +
      '<line x1="248" y1="44" x2="248" y2="800" stroke="#E2E4E9" stroke-width="1"/>' +
      '<text x="24" y="84" font-family="-apple-system,sans-serif" font-size="15" font-weight="600" fill="#0B0B0C">UnTread</text>' +
      '<rect x="16" y="106" width="216" height="32" rx="4" fill="#EFEFF2"/>' +
      '<text x="28" y="126" font-family="ui-monospace,monospace" font-size="12" fill="#8A8A93">搜索或跳转… ⌘K</text>' +
      '<text x="24" y="172" font-family="-apple-system,sans-serif" font-size="13" fill="#62626A">◎ 主对话</text>' +
      '<text x="24" y="204" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#157F59">● 等你处理 (已清零)</text>' +
      '<line x1="0" y1="226" x2="248" y2="226" stroke="#E8E9EE" stroke-width="1"/>' +
      '<text x="24" y="256" font-family="ui-monospace,monospace" font-size="11" fill="#8A8A93">PROJECTS</text>' +
      '<text x="24" y="286" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#0B0B0C">▾ ut-core</text>' +
      '<rect x="28" y="298" width="204" height="30" fill="#EFF8F4"/>' +
      '<rect x="28" y="298" width="2" height="30" fill="#157F59"/>' +
      '<text x="42" y="317" font-family="-apple-system,sans-serif" font-size="12.5" fill="#125E43">发件箱哈希锁与冲突重验</text>' +
      // Main Final Pass Stage
      '<text x="304" y="108" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">STEP 4 · FINAL VERIFIED SNAPSHOT · 14:05:42</text>' +
      '<text x="304" y="146" font-family="-apple-system,sans-serif" font-size="28" font-weight="700" fill="#0B0B0C">配对对齐完成 · 预检 4/4 全绿通过</text>' +
      '<text x="304" y="176" font-family="-apple-system,sans-serif" font-size="14" fill="#62626A">Noise NK 端到端通道已锁定，桌面端版本与 ut-hub 9f4c21a 完全一致</text>' +
      // Green success rule
      '<rect x="304" y="204" width="916" height="64" fill="#EFF8F4" stroke="#BCE0D1" stroke-width="1"/>' +
      '<rect x="304" y="204" width="3" height="64" fill="#157F59"/>' +
      '<text x="326" y="232" font-family="-apple-system,sans-serif" font-size="14" font-weight="600" fill="#125E43">✓ 全部门禁通过：SHA-256 哈希锁生效 · 双主题对比度通过 · 版本 9f4c21a 已对齐</text>' +
      '<text x="326" y="254" font-family="ui-monospace,monospace" font-size="12" fill="#157F59">hub_id=hub-94a7-c2e1  |  local_ver=9f4c21a  |  rtt=12ms  |  preflight=VERIFIED</text>' +
      // Left Verified Card
      '<rect x="304" y="296" width="444" height="356" fill="#FFFFFF" stroke="#BCE0D1" stroke-width="1"/>' +
      '<text x="332" y="334" font-family="ui-monospace,monospace" font-size="11.5" fill="#157F59">NOISE NK CHANNEL · VERIFIED</text>' +
      '<rect x="332" y="356" width="388" height="64" fill="#EFF8F4" stroke="#BCE0D1"/>' +
      '<text x="526" y="396" text-anchor="middle" font-family="ui-monospace,monospace" font-size="22" font-weight="700" fill="#125E43">✓ 9f4c21a · SYNCED</text>' +
      '<text x="332" y="454" font-family="-apple-system,sans-serif" font-size="13" fill="#0B0B0C">• 私钥保管：macOS Keychain（私钥不离机）</text>' +
      '<text x="332" y="484" font-family="-apple-system,sans-serif" font-size="13" fill="#0B0B0C">• 中继通道：Noise NK 端到端加密 · 12 ms</text>' +
      '<text x="332" y="514" font-family="-apple-system,sans-serif" font-size="13" fill="#157F59">• 对齐检查：MacBook-Studio 与 Hub 100% 一致</text>' +
      '<rect x="332" y="576" width="184" height="38" rx="19" fill="#157F59"/>' +
      '<text x="424" y="600" text-anchor="middle" font-family="-apple-system,sans-serif" font-size="13" font-weight="600" fill="#FFFFFF">✓ 准备就绪</text>' +
      // Right checklist all green
      '<rect x="776" y="296" width="444" height="356" fill="#FFFFFF" stroke="#E2E4E9" stroke-width="1"/>' +
      '<text x="804" y="334" font-family="ui-monospace,monospace" font-size="11.5" fill="#157F59">QA PRE-FLIGHT CHECKS (4 / 4 PASS)</text>' +
      '<line x1="804" y1="352" x2="1192" y2="352" stroke="#ECEEF2"/>' +
      '<text x="804" y="388" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">✓ 1. 0px Hairline 网格边界对齐</text>' +
      '<text x="804" y="430" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">✓ 2. 发件箱 SHA-256 哈希锁重算</text>' +
      '<text x="804" y="472" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">✓ 3. 暗色模式 AA/AAA 对比度校验</text>' +
      '<text x="804" y="514" font-family="ui-monospace,monospace" font-size="13" fill="#157F59">✓ 4. 终态预检绿灯与版本对齐</text>' +
      '<text x="804" y="576" font-family="ui-monospace,monospace" font-size="12" fill="#62626A">Snapshot ref: refs/ut/snap/t-core-1/e14/12</text>' +
      // Footer
      '<rect x="304" y="684" width="916" height="68" fill="#EFF8F4" stroke="#BCE0D1"/>' +
      '<text x="328" y="714" font-family="ui-monospace,monospace" font-size="12" font-weight="600" fill="#125E43">ego-browser · screenshot #4 · 14:05:42 · 预检通过终态快照</text>' +
      '<text x="328" y="736" font-family="-apple-system,sans-serif" font-size="12.5" fill="#157F59">4/4 自动化验收全部通过 · 可与 Step 1 进行 Before/After 幕布对比</text>'
    );
  }

  // ==========================================================================
  // Initial Prototype State
  // ==========================================================================

  // v6 · Shared artifact polish: calmer weights, 6–8px corners, and a native dark rendition
  // (the iframe inherits the host color-scheme, so prefers-color-scheme follows UnTread's theme).
  var V6_ARTIFACT_STYLE = [
    '<style id="ut-v6-artifact">',
    ':root{color-scheme:light dark}',
    'body{-webkit-font-smoothing:antialiased;background:#FFFFFF}',
    'body.dark{background:var(--bg)}',
    'h1{font-weight:600!important;letter-spacing:-0.02em!important}',
    'h2,h3{font-weight:600!important}',
    '.seg,.tabs,.nav-tabs{border-radius:9px!important}',
    '.seg button,.tab,.nav-tabs button,.btn-primary,.btn-ghost,.theme-btn{border-radius:7px!important}',
    '.pill{border-radius:6px!important;border-width:0.5px!important}',
    '.kpi-val,.kpi-v{font-family:-apple-system,BlinkMacSystemFont,"SF Pro Display","PingFang SC",sans-serif!important;font-weight:600!important;letter-spacing:-0.02em!important;font-variant-numeric:tabular-nums}',
    '.bar-track,.bar-fill{border-radius:3px}',
    '.hist-bar{border-radius:3px 3px 0 0}',
    '@media (prefers-color-scheme: dark){',
    ':root{--bg:#1A1A1A;--surf:#222222;--card:#222222;--ink:#EDEDED;--sub:#A3A3A3;--mut:#7C7C7C;--rail:rgba(255,255,255,0.09);--soft:#232323;--subbg:#242424;--ok:#5DB585;--warn:#DDA057;--bad:#E8705F}',
    'body{background:#1A1A1A!important;color:#E8E8E8!important}',
    'header,nav,.controls,.kpis,.kpi,.kpi-row,.grid-2,.grid,.col,.hist,.panel,.sub,.top,th,td,.cell,.cards,.stat-row,.node-row,.section-box,.hero,.hero-panel{border-color:rgba(255,255,255,0.09)!important}',
    '.pill{background:transparent!important;color:#CFCFCF!important;border-color:rgba(255,255,255,0.16)!important}',
    '.seg{background:rgba(255,255,255,0.06)!important}',
    '.seg button{color:#9A9A9A!important}',
    '.seg button.active,.tab.on{background:rgba(255,255,255,0.12)!important;color:#FFFFFF!important;box-shadow:none!important}',
    '.eyebrow,.subtitle,.kpi-label,.kpi-l,.kpi-s,.bar-meta,.hist-lbl,th,footer,.sub{color:#9A9A9A!important}',
    '[style*="color:#62626A"]{color:#A3A3A3!important}',
    '[style*="color:#8A8A93"]{color:#7C7C7C!important}',
    '[style*="color:#333"]{color:#C8C8C8!important}',
    '.bar-track{background:rgba(255,255,255,0.07)!important}',
    '.bar-fill,.hist-bar{background:#E8E8E8!important}',
    '.bar-fill.soft{background:#5DB585!important}',
    '.bar-fill.muted{background:#6E6E6E!important}',
    'ul{color:#C8C8C8!important}',
    '.kpi-delta,.tag,.tag-pass,.dot{color:#5DB585}',
    '.dot{background:#5DB585}',
    '.kpi-delta.warn,.tag.warn,.tag-warn{color:#DDA057!important}',
    'tr:hover td{background:rgba(255,255,255,0.03)!important}',
    '}',
    '</style>'
  ].join('');

  function polishArtifactHtml(html) {
    return String(html).replace('</head>', V6_ARTIFACT_STYLE + '</head>');
  }

  function createInitialState() {
    var latencyHtml = polishArtifactHtml(buildLatencyReportHtml());
    var portalHtml = polishArtifactHtml(buildProjectPortalHtml());
    var dailyHtml = polishArtifactHtml(buildDailyOverviewHtml());
    var xinghaiHtml = polishArtifactHtml(buildXinghaiStrategyHtml());

    var qaScreenshots = [
      {
        step: 1,
        time: '14:02',
        title: '配对向导初始态',
        shortTitle: '配对初始态',
        source: 'ego-browser · screenshot #1',
        viewport: '1280×800',
        note: '初始基线：检出桌面端版本 7b10e88 落后主节点、发件箱尚未运行 Dry-run 预检。',
        svg: buildShotStep1Svg()
      },
      {
        step: 2,
        time: '14:03',
        title: '发件箱草稿哈希锁校验',
        shortTitle: '哈希锁校验',
        source: 'ego-browser · screenshot #2',
        viewport: '1280×800',
        note: '改稿后 SHA-256 摘要即时刷新至 8f3d9a1c44b2e701，Dry-run 预检通过，底线 1 确认按钮就绪。',
        svg: buildShotStep2Svg()
      },
      {
        step: 3,
        time: '14:04',
        title: '夜间模式对比度回归',
        shortTitle: '夜间对比度',
        source: 'ego-browser · screenshot #3',
        viewport: '1280×800',
        note: '暗色石墨主题主正文对比度 17.6:1、次级文本 6.1:1，确认纯直线网格无交点噪点且顶边微光对齐。',
        svg: buildShotStep3Svg()
      },
      {
        step: 4,
        time: '14:05',
        title: '预检通过终态快照',
        shortTitle: '终态绿灯',
        source: 'ego-browser · screenshot #4',
        viewport: '1280×800',
        note: 'Noise NK 通道已对齐 9f4c21a，4/4 门禁全绿，可直接作为周四发布签收依据。',
        svg: buildShotStep4Svg()
      }
    ];

    var cutoverChecklistDoc = {
      id: 'art-doc-cutover',
      kind: 'doc',
      name: 'cutover-checklist.md',
      title: '周四发布窗口 · 离线重试与哈希锁切换清单',
      turn: 'Turn #2 产出',
      updatedAt: '15:44',
      size: '4.2 KB · 4 节',
      sections: [
        {
          id: 'sec-gates',
          heading: '01 切换前门禁（Go / No-Go）',
          blocks: [
            { type: 'p', text: '本次周四发布合并两项高优先级改动：发件箱 SHA-256 内容哈希锁（PR #142）与离线队列幂等重试。切换前必须确认以下四项门禁全绿：' },
            { type: 'list', items: [
              'crates/ut-hub 与 crates/ut-client 全部 38 条状态机回归测试通过（cargo test --workspace --offline）。',
              'ego-browser QA 巡检 4 步截帧全部留档，夜间模式 WCAG AA 对比度无回归。',
              '发件箱 #ob-1 经底线 1（as: owner）确认并同步至飞书「核心引擎协作群」，消除 docs/release-plan.md 口径漂移。',
              '本机 MacBook-Studio 桌面端完成 nsh-updater 对齐至 v0.30.0-dev+9f4c21a。'
            ]}
          ]
        },
        {
          id: 'sec-steps',
          heading: '02 原子切换步骤（预计 11 秒）',
          blocks: [
            { type: 'p', text: '遵循 ut-deploy 原子软链切换流程，不直接覆盖正在运行的二进制进程，确保在途 Noise NK 长连接优雅排空。' },
            { type: 'code', text: '1. ut-deploy verify --offline SHA256SUMS\n2. bash deploy/rollout-check.sh --shadow   # 先在副本目录验证\n3. ut-deploy cutover --release v0.30.0-rc4 --drain 8s\n4. ut patrol --project ut-core --verify-hash-lock' }
          ]
        },
        {
          id: 'sec-watchdog',
          heading: '03 15 秒看门狗自动回滚',
          blocks: [
            { type: 'callout', tone: 'pending', text: '若新版本在 15 秒内未输出 "hub up" 健康探针或 Noise NK 握手错误率 > 0%，看门狗自动将 current 软链切回上一版本并保留完整现场快照。' },
            { type: 'p', text: '所有工作区改动均已在本地写入 refs/ut/snap/t-core-1/e14/12，永不污染远端分支历史。' }
          ]
        },
        {
          id: 'sec-signoff',
          heading: '04 端到端签收指标',
          blocks: [
            { type: 'table', headers: ['检查项', '目标预算', '实测值', '状态'], rows: [
              ['Mac 主席位暖会话 P50', '< 25 ms', '12.2 ms', '通过'],
              ['Noise NK 1MiB 分片中位数', '< 30 ms', '18.0 ms', '通过'],
              ['发件箱哈希锁重算耗时', '< 2 ms', '0.38 ms', '通过'],
              ['VPS 兜底冷启 P99', '< 150 ms', '118.2 ms', '通过']
            ]}
          ]
        }
      ],
      rawMarkdown: [
        '# 周四发布窗口 · 离线重试与哈希锁切换清单',
        '',
        '## 01 切换前门禁（Go / No-Go）',
        '- crates/ut-hub 与 crates/ut-client 38/38 单测通过',
        '- ego-browser QA 巡检 4 步截帧全部留档',
        '- 发件箱 #ob-1 经底线 1 审批并同步至核心引擎协作群',
        '- 本机 MacBook-Studio 桌面端对齐 v0.30.0-dev+9f4c21a',
        '',
        '## 02 原子切换步骤（预计 11 秒）',
        '```bash',
        'ut-deploy verify --offline SHA256SUMS',
        'bash deploy/rollout-check.sh --shadow',
        'ut-deploy cutover --release v0.30.0-rc4 --drain 8s',
        '```',
        '',
        '## 03 15 秒看门狗自动回滚',
        '> 若 15 秒内未见 hub up 日志，自动回切上一 release 软链。',
        '',
        '## 04 端到端签收指标',
        '| 检查项 | 目标预算 | 实测值 | 状态 |',
        '| --- | --- | --- | --- |',
        '| Mac 暖会话 P50 | < 25 ms | 12.2 ms | 通过 |',
        '| Noise NK 1MiB | < 30 ms | 18.0 ms | 通过 |',
        '| 哈希锁重算 | < 2 ms | 0.38 ms | 通过 |'
      ].join('\n')
    };

    var hashLockRfcDoc = {
      id: 'art-doc-rfc',
      kind: 'doc',
      name: 'hash-lock-rfc.md',
      title: 'RFC-030 · 发件箱内容哈希锁与冲突重验协议',
      turn: 'Turn #1 产出',
      updatedAt: '15:43',
      size: '3.1 KB · 3 节',
      sections: [
        {
          id: 'rfc-problem',
          heading: '01 设计背景与防误发红线',
          blocks: [
            { type: 'p', text: '在多设备并发编辑或 agent 异步更新草稿场景下，仅靠自增版本号无法保证审批时屏幕上看到的正文与实际投递正文逐字节一致。' },
            { type: 'callout', tone: 'online', text: '核心约束：审批请求必须同时携带 expected_version 与 content_hash = sha256(channel|identity|version|body)，任意一端漂移即拒绝投递并回传最新摘要。' }
          ]
        },
        {
          id: 'rfc-protocol',
          heading: '02 状态机与冲突返回体',
          blocks: [
            { type: 'code', text: 'ApproveReq {\n  outbox_id: String,\n  expected_version: u32,\n  content_hash: [u8; 32],\n  identity: Identity::Owner | Identity::Bot,\n}\n\nErr::HashLockMismatch { latest_version, latest_hash }' }
          ]
        },
        {
          id: 'rfc-client',
          heading: '03 客户端交互约束',
          blocks: [
            { type: 'list', items: [
              '用户修改正文任意字符时，即时重算本地 SHA-256 并清除 preflight_passed 标记。',
              'as: owner（底线 1）统一由本人点按主按钮确认，按钮绑定当前哈希，改稿即失效。',
              '投递成功仅以 passive 事件写回发起线程，不额外触发新一轮 agent run。'
            ]}
          ]
        }
      ],
      rawMarkdown: [
        '# RFC-030 · 发件箱内容哈希锁与冲突重验协议',
        '',
        '## 01 设计背景与防误发红线',
        '审批请求必须同时携带 expected_version 与 content_hash，任意漂移即返回 HashLockMismatch。',
        '',
        '## 02 状态机与冲突返回体',
        'ApproveReq { outbox_id, expected_version, content_hash, identity }',
        '',
        '## 03 客户端交互约束',
        '- 改稿即时重算 SHA-256 并清除预检状态',
        '- 底线 1 使用绑定哈希的亲手确认按钮',
        '- 回执以 passive 事件写回发起线程'
      ].join('\n')
    };

    var coreArtifacts = [
      {
        id: 'art-html-latency',
        kind: 'html',
        name: 'latency-prewarm-report.html',
        title: 'ACP 暖会话预热与 Noise NK 分片延迟报告',
        turn: 'Turn #4 产出',
        updatedAt: '15:46',
        summary: '完整独立交互式基准网页 · 支持节点筛选、冷启对比与表头排序',
        html: latencyHtml
      },
      {
        id: 'art-html-portal',
        kind: 'html',
        name: 'project-portal-mock.html',
        title: 'UnTread Studio 项目交付门户草案',
        turn: 'Turn #5 产出',
        updatedAt: '15:47',
        summary: '多栏目响应式门户网页草案 · 支持页面内双主题与标签切换',
        html: portalHtml
      },
      {
        id: 'art-shots-qa',
        kind: 'screenshots',
        name: 'QA 巡检 4 步轨迹',
        title: '过程截图 · QA 巡检 4 步轨迹',
        turn: 'Turn #3 产出',
        updatedAt: '14:05',
        summary: 'ego-browser 自动化巡检截帧（4 张）· 支持胶片条与前后对比幕布',
        shots: qaScreenshots
      },
      cutoverChecklistDoc,
      hashLockRfcDoc
    ];

    var xinghaiDocxArt = {
      id: 'art-docx-xinghai',
      kind: 'docx',
      name: '星海合作备忘录-批注版.docx',
      title: '星海合作备忘录 v2 · 逐条风险批注与修改退路',
      turn: 'Turn #2 产出',
      updatedAt: '15:18',
      size: '84 KB · 5 处批注',
      sourceFile: 'contracts/星海合作备忘录-v2.docx',
      outputFile: 'contracts/星海合作备忘录-批注版.docx',
      originalHash: '4e9a7c2b10f8d3a1',
      hashVerified: true,
      annotations: [
        {
          id: 'ann-1',
          clause: '第 3.2 条 · 排他合作期',
          severity: 'high',
          severityLabel: '高风险',
          quote: '「自本备忘录签署之日起十八（18）个月内，乙方不得在相关软件与协作产品领域与任何第三方开展同类合作或试点。」',
          risk: '18 个月全行业排他远超 12-08 拍板底线（6 个月），且无对方采购保底或里程碑解除条款，会直接锁死明年 Q1–Q3 其他合作通道。',
          suggestion: '改为「排他期 6 个月，且仅限于明确定义的单一垂直交付场景」；若对方内部审批确有阻力，退路为「6+3 阶梯式（首期回款 40% 且里程碑达标才触发续 3 个月）」，绝不接受口头先签后补。'
        },
        {
          id: 'ann-2',
          clause: '第 5.4 条 · 违约责任与赔付上限',
          severity: 'high',
          severityLabel: '高风险',
          quote: '「若乙方未按期交付关键节点，须向甲方支付本协议总金额三倍（300%）的违约金并赔偿全部间接损失。」',
          risk: '单方 3 倍惩罚性赔付叠加「全部间接损失」，责任极度不对等，且未排除甲方需求变更或评审延迟导致的顺延。',
          suggestion: '改为双方对等条款：违约责任上限锁定为「实际已支付合同金额的 100%」，明确排除间接/预期利润损失，并增加「因甲方原因延迟则交付期等额顺延」。'
        },
        {
          id: 'ann-3',
          clause: '第 6.1 条 · 阶段交付与验收口径',
          severity: 'medium',
          severityLabel: '中风险',
          quote: '「每阶段成果须经甲方书面确认满意后方视为验收通过，未获确认前不触发下一阶段付款。」',
          risk: '「主观满意」缺乏客观边界，容易导致尾款与排期被无限期拖延。',
          suggestion: '挂接附件 B《4 项可量化验收清单》，并约定「交付后 5 个工作日内未提出书面具体异议的，视为自动验收通过」。'
        },
        {
          id: 'ann-4',
          clause: '第 7.3 条 · 知识产权归属',
          severity: 'medium',
          severityLabel: '中风险',
          quote: '「合作期间产生及使用的全部代码、模板与自动化脚本，其知识产权归双方共有。」',
          risk: '「及使用的」四个字会把我们既有的内部工具链、引擎框架也一并卷入共有，属于重大隐患。',
          suggestion: '删除「及使用的」，显式增加附件 A《既有背景知识产权清单》，明确既有框架与通用组件 100% 归己方所有，仅向本项目授予非独占使用许可。'
        },
        {
          id: 'ann-5',
          clause: '第 9.2 条 · 保密义务与例外情形',
          severity: 'low',
          severityLabel: '留意',
          quote: '「双方对本备忘录及合作过程中获知的全部信息承担永久保密义务。」',
          risk: '缺少法定强制披露、合规审计及已公开信息的标准例外条款。',
          suggestion: '补齐标准保密例外（已公开信息、独立开发所得、依法律/监管要求披露），并将保密期设为终止后 3 年（核心商业秘密除外）。'
        }
      ],
      rawMarkdown: '# 星海合作备忘录-批注版.docx\n\n原件：contracts/星海合作备忘录-v2.docx（原件 SHA-256 4e9a7c2b10f8d3a1 未改动）\n共 5 条批注：3.2 排他期（高）、5.4 违约金（高）、6.1 验收口径（中）、7.3 既有 IP（中）、9.2 保密例外（留意）。'
    };

    var xinghaiHtmlArt = {
      id: 'art-html-xinghai',
      kind: 'html',
      name: '合作战略推演.html',
      title: '星海合作备忘录 · 谈判边界与三套退路推演',
      turn: 'Turn #3 产出',
      updatedAt: '15:22',
      summary: '完整独立交互推演页 · 可切换稳健底线 / 里程碑互让 / 暂缓签约三套方案',
      html: xinghaiHtml
    };

    var projects = [
      {
        id: 'xinghai-mou',
        name: '星海战略合作',
        kind: 'non-code',
        domainLabel: '商务合作',
        health: 'amber',
        healthLabel: '条款拉扯中',
        short: 'XH',
        path: '~/deals/xinghai',
        branch: null,
        channelSummary: '飞书 #星海合作群 · 邮箱 tag:xinghai · ~/deals/xinghai',
        expanded: true,
        definition: {
          summary: '与星海科技（虚构伙伴）敲定 2027 年度协作软件联合方案框架备忘录。核心目标是拿下首批试点订单并保住核心引擎与外部扩展自主权；明确底线是排他期不超过 6 个月、违约赔付双方按实付金额对等封顶、既有工具链 100% 归己方。关键干系人：陈默（对方商务）、林岚（内部法务协同）。目标签字节点：12 月 15 日前。',
          sources: '来源：飞书 #星海合作群 · 飞书 #法务与商务内部群 · 邮箱 tag:xinghai · 本地目录 ~/deals/xinghai · 每 2h 自动归纳',
          updatedAt: '6 分钟前'
        },
        verdict: {
          tone: 'amber',
          text: '目前卡在排他期与违约上限两处核心分歧，本质是对方希望借框架协议锁死我方明年 Q1–Q3 外部通道。12-08 内部已拍板「6 个月硬上限、不先签后补」，但陈默今日回传的 v2 修订稿仍保留 18 个月全行业排他并试探先签框架再补补充协议。5 处批注副本与三套谈判退路已备齐，下一步等你确认底线回复发出，把选择权交回对方。',
          refs: [
            { label: '12-08 排他底线拍板', kind: 'event', eventId: 'ev-xh-1208-1' },
            { label: '星海合作备忘录-批注版.docx', kind: 'artifact', artifactId: 'art-docx-xinghai', threadId: 't-xinghai-1' },
            { label: '合作战略推演.html', kind: 'artifact', artifactId: 'art-html-xinghai', threadId: 't-xinghai-1' }
          ]
        },
        events: [
          {
            id: 'ev-xh-1210-1',
            date: '12-10',
            dayLabel: '今天',
            time: '14:48',
            category: 'blocker',
            blockerStatus: 'waiting', // 'unresolved' | 'waiting' | 'resolved'
            title: '陈默回传 v2 修订稿，仍保留 18 个月排他并提议「先签框架再补补充协议」',
            summary: '直接违背 12-08 内部拍板底线；3.2 排他期与 5.4 单方 3 倍违约金均未改动。',
            source: '邮件 · 陈默',
            channel: '邮件 · 星海合作备忘录 v2 条款确认',
            hasChat: false,
            attribution: '巡检自动归因：邮件标签 tag:xinghai 且收件人为陈默，正文直接命中 12-08 拍板的第 3.2 / 5.4 条底线，自动标为「卡点 · 等对方」。',
            evidence: [
              { speaker: '陈默（星海商务）', time: '12-09 18:10', text: '我们法务看一版，周三晚前把排他和违约两处修订意见发出来。' },
              { speaker: '陈默（星海商务）', time: '12-10 14:48', text: '附件是法务改好的《星海合作备忘录-v2.docx》。排他期还是先按 18 个月写着，违约上限我们领导想先保留原样，你们看能不能本周先把框架签下来，后面走补充协议调整？' }
            ],
            draftPreset: {
              identity: 'owner',
              channel: '邮件 · 星海合作备忘录',
              target: '陈默（星海合作方）、抄送林岚',
              title: '回复陈默：坚守 6 个月排他与违约对等底线',
              body: '陈默好，v2 批注版已看完，附件标了 5 处具体修改。核心就两处底线：排他期我们上限是 6 个月（可附同等条件优先续约权），违约上限需按实付金额 100% 双方对等封顶，不走「先签后补协议」。这两处定下，其余条款本周就能签；若贵司暂难调整，我们也可以先签 4 周无排他小试点。'
            }
          },
          {
            id: 'ev-xh-1210-2',
            date: '12-10',
            dayLabel: '今天',
            time: '15:10',
            category: 'dynamic',
            title: '林岚确认附件 A《既有工具链排除清单》模板已备齐，明午前完成开源协议复核',
            summary: '确保第 7.3 条知识产权条款不会把内部既有框架卷入共有。',
            source: '飞书 · 法务与商务内部群',
            channel: '飞书群 · 法务与商务内部群',
            hasChat: false,
            attribution: '巡检自动归因：来自已关联飞书群「法务与商务内部群」，涉及附件 A 与既有 IP 排除边界。',
            evidence: [
              { speaker: '林岚（法务协同）', time: '12-10 15:10', text: '附件 A《既有背景知识产权清单》模板我整理好了，把咱们既有引擎和通用脚手架都列进去了，明午前我再核一遍开源协议条目就可以随终稿发。' }
            ],
            draftPreset: {
              identity: 'owner',
              channel: '飞书群 · 法务与商务内部群',
              target: '林岚（内部法务）',
              title: '确认附件 A 复核节奏',
              body: '收到林岚，明午前核完发我就行，我这边先给陈默回清 3.2 和 5.4 的底线。'
            }
          },
          {
            id: 'ev-xh-1210-3',
            date: '12-10',
            dayLabel: '今天',
            time: '15:22',
            category: 'artifact',
            title: '产出 5 处条款风险批注副本（原件未改）与三套谈判退路推演页',
            summary: '星海合作备忘录-批注版.docx + 合作战略推演.html · 原件 SHA-256 校验未改动',
            source: '产出 · DOCX / HTML',
            hasChat: true,
            threadId: 't-xinghai-1',
            artifactId: 'art-docx-xinghai',
            secondaryArtifactId: 'art-html-xinghai'
          },
          {
            id: 'ev-xh-1209-1',
            date: '12-09',
            dayLabel: '周三',
            time: '18:10',
            category: 'dynamic',
            title: '陈默在对接群承诺周三晚前发回法务修订稿（实际顺延至今日下午）',
            summary: '对方内部法务对排他期限与违约条款存在分歧，拉长了反馈周期。',
            source: '飞书 · 星海合作对接群',
            channel: '飞书群 · 星海合作对接群',
            hasChat: false,
            attribution: '巡检自动归因：来自关联群「星海合作对接群」，记录对方承诺交付节点。',
            evidence: [
              { speaker: '陈默（星海商务）', time: '12-09 18:10', text: '法务同事今天在过 3.2 和 5.4，我催一下，争取今晚前把修订版邮件发你们。' }
            ]
          },
          {
            id: 'ev-xh-1208-1',
            date: '12-08',
            dayLabel: '周二',
            time: '19:20',
            category: 'decision',
            title: '内部拍板：排他期硬上限 6 个月、不接受先签后补，谈不拢改推 4 周无排他小试点',
            summary: '同时锁死红线：既有内部工具链与通用框架 100% 归己方，不纳入双方共有。',
            source: '飞书 · 法务与商务内部群',
            channel: '飞书群 · 法务与商务内部群',
            hasChat: false,
            attribution: '巡检自动归因：识别为本人明确拍板结论，已沉淀为星海战略合作项目硬边界。',
            evidence: [
              { speaker: '林岚（法务协同）', time: '12-08 19:14', text: '18 个月全行业排他没有保底采购，明年上半年会被直接卡死，建议设个硬上限。' },
              { speaker: '我', time: '12-08 19:20', text: '定下来：排他期硬上限 6 个月且仅限单一细分场景，不接受先签后补协议；如果对方咬死 18 个月，我们就跳过框架，改推 4 周无排他小试点。' }
            ]
          },
          {
            id: 'ev-xh-1206-1',
            date: '12-06',
            dayLabel: '周日',
            time: '16:40',
            category: 'progress',
            title: '完成 v1 首轮条款逐条标注，并向陈默发出 7 项核心修订诉求',
            summary: '聚焦排他范围、违约对等、验收客观清单与既有 IP 排除四块。',
            source: '邮件 · 我方发件',
            channel: '邮件 · 星海合作备忘录 v1 反馈',
            hasChat: false,
            attribution: '巡检自动归因：邮箱 tag:xinghai 发件记录，标记 v1 → v2 谈判轮次推进。',
            evidence: [
              { speaker: '我', time: '12-06 16:40', text: '陈默好，v1 备忘录我们逐条过完了，核心有 7 项修改意见（重点在 3.2 排他期、5.4 违约上限、6.1 验收口径与 7.3 既有 IP 归属），详见附件清单，方便的话周三前碰一版。' }
            ]
          },
          {
            id: 'ev-xh-1203-1',
            date: '12-03',
            dayLabel: '上周四',
            time: '11:05',
            category: 'dynamic',
            title: '收到星海科技发来的框架合作备忘录 v1 初稿与首批试点范围说明',
            summary: '原件归档至 ~/deals/xinghai/星海合作备忘录-v1.docx。',
            source: '邮件 · 陈默',
            channel: '邮件 · 星海框架合作初稿',
            hasChat: false,
            attribution: '巡检自动归因：星海战略合作项目立项首封邮件及附件归档。',
            evidence: [
              { speaker: '陈默（星海商务）', time: '12-03 11:05', text: '附件是咱们之前聊的年度联合方案框架备忘录 v1 初稿和试点范围说明，烦请查收，咱们争取 12 月中旬前把框架落下来。' }
            ]
          }
        ],
        patrol: {
          updatedAt: '6 分钟前',
          status: '条款拉扯中',
          agent: 'claude · Haiku 5.5（关工具）',
          sources: [
            { label: '飞书「星海合作对接群」', count: 22, kind: 'feishu' },
            { label: '飞书「法务与商务内部群」', count: 14, kind: 'feishu' },
            { label: '邮件 tag:xinghai', count: 6, kind: 'mail' },
            { label: '本地目录 ~/deals/xinghai', count: 3, kind: 'folder' }
          ],
          sections: [
            {
              key: 'progress',
              title: '态势与进展',
              tone: 'online',
              items: [
                {
                  text: '已收到陈默发来的星海合作备忘录-v2.docx；Agent 已在不改动原件前提下产出 5 处条款批注副本及三套退路推演。',
                  cites: ['邮件 · 星海合作备忘录 14:48', 'contracts/星海合作备忘录-批注版.docx']
                }
              ]
            },
            {
              key: 'drift',
              title: '核心分歧与风险',
              tone: 'danger',
              items: [
                {
                  text: '对方 v2 仍保留 18 个月全行业排他与单方 3 倍违约赔付，并提议先签框架再补补充协议。',
                  cites: ['邮件 · 星海合作备忘录 14:48']
                }
              ]
            }
          ],
          waitingOn: [],
          decisions: [
            { date: '12-08', text: '排他期硬上限为 6 个月；若对方咬死 18 个月则转签 4 周无排他小试点。', cite: '飞书 · 法务与商务内部群 12-08 19:20' }
          ]
        },
        actions: [
          { id: 'act-xh-patrol', label: '刷新巡检', cmd: 'ut patrol --project xinghai-mou', node: 'Hub', desc: '汇总飞书群、邮件与本地目录最新事件' },
          { id: 'act-xh-nudge', label: '起草底线回复', cmd: 'ut draft-reply --project xinghai-mou', node: 'Hub', desc: '按 12-08 拍板口径起草回复入待批草稿' }
        ]
      },
      {
        id: 'huadong-delivery',
        name: '华东自动化交付',
        kind: 'non-code',
        domainLabel: '现场交付',
        health: 'red',
        healthLabel: 'B2 线断连卡点',
        short: 'HD',
        path: '~/delivery/huadong-line3',
        branch: null,
        channelSummary: '飞书 #华东现场交付群 · 现场日志 · 邮箱 tag:huadong-ops',
        expanded: false,
        definition: {
          summary: '华东区域三号装配车间（B1 / B2 两条产线）调度终端与视觉质检系统现场交付。目标是 12 月 18 日前完成连续 72 小时稳定性拷机并通过客户工艺与安环联合签收；实施边界是不改动底层 PLC 固件，只经标准 OPC-UA 网关交互。关键干系人：许航（现场实施负责）、周牧（后端协议支持）、林岚（验收测试统筹）。',
          sources: '来源：飞书 #华东现场交付群 · 现场网关日志 · 邮箱 tag:huadong-ops · 每 2h 自动归纳',
          updatedAt: '4 分钟前'
        },
        verdict: {
          tone: 'red',
          text: 'B1 产线已连续稳定跑满 48 小时且获客户工艺组认可，但 B2 产线今日升级 v2.4.2 后出现机械臂通信偶发断连（2 小时内 3 次心跳超时），直接阻断明早联合拷机启动。把时间线串起来看，根因高度指向 12-09 客户网络组临时把安全网闸心跳检测周期从 1s 调成了 2s，而我方 v2.4.2 仍按 1500ms 判定断线。现在等你拍板：今晚先回退 B2 到 v2.4.1 保住明早拷机，还是让周牧连夜出热补丁。',
          refs: [
            { label: '今天 B2 机械臂断连报障', kind: 'event', eventId: 'ev-hd-1210-1' },
            { label: '12-09 网闸心跳周期变更', kind: 'event', eventId: 'ev-hd-1209-1' }
          ]
        },
        events: [
          {
            id: 'ev-hd-1210-1',
            date: '12-10',
            dayLabel: '今天',
            time: '17:12',
            category: 'blocker',
            blockerStatus: 'unresolved',
            title: '许航现场报障：B2 线机械臂 2 小时内断连 3 次，报错心跳超时 1500ms',
            summary: 'B2 产线被迫暂停联调，若今晚不处理将错过明早 08:00 客户联合拷机窗口。',
            source: '飞书 · 华东现场交付群',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：关联群「华东现场交付群」高优先级报障，且时间上紧接 12-09 网闸心跳调整与今日 14:30 v2.4.2 升级。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-10 17:12', text: '紧急同步：B2 线下午升完 v2.4.2 后，三号机械臂两小时内掉了 3 次线，都是报 heartbeat timeout 1500ms。B1 线（还在 v2.4.1）完全正常。' },
              { speaker: '周牧（后端协议）', time: '12-10 17:19', text: '我刚看了日志，昨天现场网闸心跳不是被客户网络组改到 2s 了吗？v2.4.2 收紧了严格超时检查，1500ms 刚好撞在 2s 周期上。' },
              { speaker: '林岚（验收统筹）', time: '12-10 17:24', text: '明早 8 点客户工艺组要来开 72 小时拷机，咱们得尽快定：今晚先回退 B2 到 v2.4.1，还是等周牧出补丁再压测？' }
            ],
            logExcerpt: '[16:08:14] opcua-gw WARN  line=B2 arm=arm-03 heartbeat timeout (1502ms > limit 1500ms)\n[16:41:09] opcua-gw WARN  line=B2 arm=arm-03 reconnect cycle #2 (downtime 4.8s)\n[17:09:51] opcua-gw ERROR line=B2 arm=arm-03 safety interlock triggered, line paused',
            draftPreset: {
              identity: 'owner',
              channel: '飞书群 · 华东现场交付群',
              target: '许航、周牧、林岚（华东现场交付群）',
              title: '拍板：B2 线今晚先回退 v2.4.1 保明早拷机',
              body: '按稳妥方案走：许航今晚先把 B2 线回退到 v2.4.1，确保明早 8 点联合拷机准时启动；周牧明天白天把心跳阈值改为可配置并按 2s 网闸周期做好离线回归，不连夜在现场热更。'
            }
          },
          {
            id: 'ev-hd-1210-2',
            date: '12-10',
            dayLabel: '今天',
            time: '14:30',
            category: 'progress',
            title: '现场完成 B2 产线调度终端升级至 v2.4.2（含视觉质检新批次模型）',
            summary: '许航按变更单在午休停机窗口完成部署，质检误报率降至 0.18%。',
            source: '现场部署记录 · 许航',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：现场变更记录自动归入华东自动化交付时间线。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-10 14:30', text: 'B2 线午休窗口升完 v2.4.2 了，新批次视觉模型跑了 200 件抽检，误报率 0.18%，节拍 1.62s/件，准备下午接着跑连续压测。' }
            ]
          },
          {
            id: 'ev-hd-1210-3',
            date: '12-10',
            dayLabel: '今天',
            time: '10:18',
            category: 'dynamic',
            title: 'B1 产线连续运行满 48 小时，零漏检、零掉线，客户工艺组口头认可节拍',
            summary: 'B1 保持 v2.4.1 稳定运行，已过 72 小时拷机三分之二进度。',
            source: '飞书 · 华东现场交付群',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：林岚同步的现场阶段进展，无须开启代理对话。',
            evidence: [
              { speaker: '林岚（验收统筹）', time: '12-10 10:18', text: '好消息：B1 产线刚满 48 小时连续跑机，零漏检、零断线，客户工艺组张工刚巡完线口头认可了当前节拍。' }
            ]
          },
          {
            id: 'ev-hd-1209-1',
            date: '12-09',
            dayLabel: '周三',
            time: '19:45',
            category: 'dynamic',
            title: '客户网络组临时将车间安全网闸心跳检测周期由 1s 调至 2s，未提前通知我方',
            summary: '许航在晚班交接时发现网闸配置变更并留痕，成为今日 B2 断连的关键线索。',
            source: '现场交接记录 · 许航',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：与今日 B2 线 1500ms 心跳超时事件高度关联，已自动串入现状判断。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-09 19:45', text: '记一笔现场变化：晚班交接时听说客户网络组下午把三号车间安全网闸的心跳包检测周期从 1s 放宽到了 2s，目前 B1 线看着没受影响，先留个底。' }
            ]
          },
          {
            id: 'ev-hd-1209-2',
            date: '12-09',
            dayLabel: '周三',
            time: '15:20',
            category: 'blocker',
            blockerStatus: 'waiting',
            title: '客户工厂安环部尚未签回《夜间拷机值守授权单》，可能影响周末无人值守',
            summary: '许航已提交申请表，等客户安环主管签字回传。',
            source: '邮件 · 许航抄送',
            channel: '邮件 · 三号车间夜间拷机值守申请',
            hasChat: false,
            attribution: '巡检自动归因：邮箱 tag:huadong-ops 抄送记录，涉及周末拷机前置许可。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-09 15:20', text: '《三号车间夜间拷机值守授权单》已送客户安环部审批，对方反馈周五中午前签回；若周五下午未回，周六晚间需安排人驻厂值守。' }
            ],
            draftPreset: {
              identity: 'owner',
              channel: '飞书私聊 · 许航',
              target: '许航（现场实施）',
              title: '跟进安环部夜间拷机授权单',
              body: '许航，安环部那张《夜间拷机值守授权单》明午记得再催一下，拿不到的话我们提前排好周末轮班，别临场被动。'
            }
          },
          {
            id: 'ev-hd-1208-1',
            date: '12-08',
            dayLabel: '周二',
            time: '16:00',
            category: 'decision',
            title: '三方碰头会定下最终验收门槛：连续 72 小时误报率 < 0.3%、单件节拍 ≤ 1.8s',
            summary: '确认不修改底层 PLC 固件，验收通过后 5 个工作日内触发尾款节点。',
            source: '会议纪要 · 林岚',
            channel: '会议纪要 · 华东三号车间验收对齐会',
            hasChat: false,
            attribution: '巡检自动归因：会议纪要正式签收标准，纳入项目边界记录。',
            evidence: [
              { speaker: '林岚（验收统筹）', time: '12-08 16:00', text: '三方验收口径书面确认：① B1/B2 连续 72 小时稳定性拷机；② 视觉质检误报率 < 0.3%、漏检率为 0；③ 单件节拍 ≤ 1.8s；④ 仅经 OPC-UA 网关交互，不动底层 PLC。' }
            ]
          },
          {
            id: 'ev-hd-1206-1',
            date: '12-06',
            dayLabel: '周日',
            time: '18:30',
            category: 'progress',
            title: 'B1 产线首发 v2.4.1 上线并完成首批 500 件盲测标定',
            summary: '实测漏检 0 件、误报 1 件（0.20%），单件平均节拍 1.66s。',
            source: '飞书 · 华东现场交付群',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：B1 线里程碑部署推进记录。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-06 18:30', text: 'B1 产线 v2.4.1 首批 500 件盲测收工：漏检 0、误报 1（0.20%），节拍 1.66s，下周一正式起 72h 拷机。' }
            ]
          },
          {
            id: 'ev-hd-1203-1',
            date: '12-03',
            dayLabel: '上周四',
            time: '11:40',
            category: 'blocker',
            blockerStatus: 'resolved',
            title: '三号车间金属件光源反光导致边缘识别抖动（12-05 加装偏振片后已消解）',
            summary: '已通过硬件偏振滤镜 + 曝光锁定彻底解决，未再复现。',
            source: '现场问题单 · 许航',
            channel: '飞书群 · 华东现场交付群',
            hasChat: false,
            attribution: '巡检自动归因：历史现场问题及闭环记录，保留以便复盘追溯。',
            evidence: [
              { speaker: '许航（现场实施）', time: '12-03 11:40', text: '上午强日光斜射进三号车间，金属壳体反光导致 2 号相机边缘识别偶发抖动，准备订偏振片和遮光罩。' },
              { speaker: '许航（现场实施）', time: '12-05 15:10', text: '更新：偏振片装好重跑 300 件全稳，反光抖动问题关闭。' }
            ]
          }
        ],
        patrol: {
          updatedAt: '4 分钟前',
          status: 'B2 线断连卡点',
          agent: 'claude · Haiku 5.5（关工具）',
          sources: [
            { label: '飞书「华东现场交付群」', count: 38, kind: 'feishu' },
            { label: '现场 OPC-UA 网关日志', count: 12, kind: 'folder' },
            { label: '邮件 tag:huadong-ops', count: 5, kind: 'mail' }
          ],
          sections: [
            {
              key: 'drift',
              title: '当前阻断',
              tone: 'danger',
              items: [
                { text: 'B2 产线升级 v2.4.2 后机械臂心跳超时 1500ms 断连 3 次，疑与 12-09 网闸周期调为 2s 冲突。', cites: ['飞书 · 华东现场交付群 17:12'] }
              ]
            }
          ],
          waitingOn: [],
          decisions: [
            { date: '12-08', text: '最终验收门槛：连续 72 小时误报率 < 0.3%、单件节拍 ≤ 1.8s。', cite: '会议纪要 12-08' }
          ]
        },
        actions: [
          { id: 'act-hd-patrol', label: '刷新现场巡检', cmd: 'ut patrol --project huadong-delivery', node: 'Hub', desc: '汇总现场交付群与网关最新日志' },
          { id: 'act-hd-sync', label: '生成今日同步', cmd: 'ut draft-sync --project huadong-delivery', node: 'Hub', desc: '起草 B1/B2 线当日状态汇报草稿' }
        ]
      },
      {
        id: 'ut-core',
        name: 'UnTread v0.30',
        kind: 'code',
        domainLabel: '研发重构',
        health: 'normal',
        healthLabel: '稳步推进',
        short: 'UT',
        path: '~/work/ut-core',
        branch: 's1/artifact-stage',
        channelSummary: 'GitHub Studio/ut-core · 飞书 #核心引擎协作群 · ~/work/ut-core',
        expanded: true,
        definition: {
          summary: 'UnTread 桌面端与核心引擎 v0.30 Rust 重构里程碑。核心目标是把「项目叙事档案、跨源事件时间线、发件箱 SHA-256 哈希锁审批、宽屏产物活页」收进同一个克制的原生桌面工作台，支持 Mac 优先 + VPS 暖兜底与零外链离线运行。关键干系人：林岚（测试验收）、周牧（Rust 后端与 Noise NK 传输）、宋明（运维探针）。发版窗口：周四晚 21:00。',
          sources: '来源：GitHub Studio/ut-core · 飞书 #核心引擎协作群 · 本地仓库 ~/work/ut-core · 每 2h 自动归纳',
          updatedAt: '8 分钟前'
        },
        verdict: {
          tone: 'normal',
          text: '研发主线全线绿灯：PR #397（桌面端单树工作台与活页舞台）CI 4/4 通过，PR #142 发件箱哈希锁 38/38 单测与 Noise NK 1 MiB 压测中位数 18 ms 均达标。当前只剩两件轻量收口：一是向林岚和群里正式确认周四发版带上离线队列重试并更新 docs/release-plan.md；二是催周牧发来压测接口参数清单（已超约定 1 天）。',
          refs: [
            { label: '今天林岚追问发版口径', kind: 'event', eventId: 'ev-ut-1210-1' },
            { label: 'latency-prewarm-report.html', kind: 'artifact', artifactId: 'art-html-latency', threadId: 't-core-1' },
            { label: 'QA 巡检 4 步轨迹', kind: 'artifact', artifactId: 'art-shots-qa', threadId: 't-core-1' }
          ]
        },
        events: [
          {
            id: 'ev-ut-1210-1',
            date: '12-10',
            dayLabel: '今天',
            time: '16:05',
            category: 'blocker',
            blockerStatus: 'unresolved',
            title: '林岚在群内追问周四发版是否带离线队列重试，docs/release-plan.md 口径滞后',
            summary: '测试组排期等最终口径；仓库文档仍写「下周二窗口合入」，草稿 #ob-1 待审批发出。',
            source: '飞书 · 核心引擎协作群',
            channel: '飞书群 · 核心引擎协作群',
            hasChat: false,
            attribution: '巡检自动归因：比对飞书群原话与 docs/release-plan.md 第 42 行发现发布窗口口径漂移。',
            evidence: [
              { speaker: '周牧（后端核心）', time: '12-10 14:20', text: 'Noise NK 1 MiB 分片压测跑完了，端到端中位数稳定在 18 ms，P99 也在 30 ms 内。' },
              { speaker: '林岚（测试验收）', time: '12-10 16:05', text: '收到。另外问下，周四发版到底带不带离线队列重试？docs/release-plan.md 里还是写下周二，测试组这边排期要定一下。' }
            ],
            logExcerpt: 'docs/release-plan.md:42\n- 离线队列幂等重试（PR #142）：暂定下周二窗口合入（待回归确认）。',
            draftPreset: {
              identity: 'owner',
              channel: '飞书群 · 核心引擎协作群',
              target: '核心引擎协作群（林岚、周牧等 6 人）',
              title: '同步周四带离线重试发布口径',
              body: '周四发布确认带上离线队列重试（PR #142 今晚合入），docs/release-plan.md 同步更新为周四窗口；如今晚回归有异常再顺延。'
            }
          },
          {
            id: 'ev-ut-1210-2',
            date: '12-10',
            dayLabel: '今天',
            time: '15:46',
            category: 'artifact',
            title: '产出 ACP 暖会话预热与 Noise NK 分片延迟基准报告（P50 12.2 ms）',
            summary: 'latency-prewarm-report.html · 240 轮采样，离线交互式图表与表头排序',
            source: '产出 · HTML WebView',
            hasChat: true,
            threadId: 't-core-1',
            artifactId: 'art-html-latency'
          },
          {
            id: 'ev-ut-1210-3',
            date: '12-10',
            dayLabel: '今天',
            time: '14:05',
            category: 'artifact',
            title: '产出 ego-browser QA 自动化巡检 4 步轨迹（含夜间模式对比度前后对比）',
            summary: '4 帧高清过程截图 · 暗色主正文对比度 17.6:1，全部门禁绿灯',
            source: '产出 · 过程截图 (4张)',
            hasChat: true,
            threadId: 't-core-1',
            artifactId: 'art-shots-qa'
          },
          {
            id: 'ev-ut-1210-4',
            date: '12-10',
            dayLabel: '今天',
            time: '14:22',
            category: 'progress',
            title: 'PR #397 CI 4/4 全绿；子任务 live-ops 节点恢复已完成并归档',
            summary: 'cargo test 38/38 passed · leak-guard clean · 桌面端与 Hub 握手恢复正常。',
            source: 'GitHub · PR #397',
            hasChat: true,
            threadId: 't-core-1-w1',
            attribution: '巡检自动归因：GitHub CI 状态与子任务回告合并记录。',
            evidence: [
              { speaker: 'CI Bot · Studio/ut-core', time: '12-10 14:22', text: 'PR #397 (s1/artifact-stage) checks 4/4 passed: rust-test ✓, clippy ✓, leak-guard ✓, prototype-check ✓.' }
            ]
          },
          {
            id: 'ev-ut-1209-1',
            date: '12-09',
            dayLabel: '周三',
            time: '20:15',
            category: 'decision',
            title: '拍板锁定 A 方案视觉基调：0px 细线网格、零铆钉，Liquid Glass 仅用于浮起动词',
            summary: '并确立「项目页大做减法，收成叙事档案 + 一行一天全源时间线」。',
            source: '飞书 · 核心引擎协作群',
            channel: '飞书群 · 核心引擎协作群',
            hasChat: false,
            attribution: '巡检自动归因：本人设计走查拍板原话，已写入设计锁。',
            evidence: [
              { speaker: '我', time: '12-09 20:15', text: '桌面端就锁 A 方案：0px 细线网格、去掉铆钉装饰，Liquid Glass 只留给浮起的按钮组、分段条、输入框和滑块。' }
            ]
          },
          {
            id: 'ev-ut-1209-2',
            date: '12-09',
            dayLabel: '周三',
            time: '12:00',
            category: 'blocker',
            blockerStatus: 'waiting',
            title: '等周牧发出 Noise NK 压测接口参数清单（已超约定时间 1 天）',
            summary: '发版前需核对最后 4 项压测参数阈值。',
            source: '飞书私聊 · 周牧',
            channel: '飞书私聊 · 周牧',
            hasChat: false,
            attribution: '巡检自动归因：周牧 12-08 承诺「周三中午前发你」，至今未见回传附件。',
            evidence: [
              { speaker: '我', time: '12-08 17:35', text: '周牧，压测完把接口清单和参数发我一份，周四发版前核对下。' },
              { speaker: '周牧（后端核心）', time: '12-08 17:40', text: '收到，我把压测接口清单理完，周三中午前发你。' }
            ],
            draftPreset: {
              identity: 'owner',
              channel: '飞书私聊 · 周牧',
              target: '周牧（后端核心）',
              title: '轻催周牧：Noise NK 压测接口清单',
              body: '周牧，周三说好的 Noise NK 压测接口清单方便发一下吗？今晚发版前我核对一遍参数就收口。'
            }
          },
          {
            id: 'ev-ut-1208-1',
            date: '12-08',
            dayLabel: '周二',
            time: '18:05',
            category: 'progress',
            title: 'PR #142 发件箱 SHA-256 内容哈希锁与离线重试 38/38 单测通过',
            summary: '任意改稿即时重算摘要并清除预检，杜绝审批与投递正文漂移。',
            source: 'GitHub · PR #142',
            hasChat: false,
            attribution: '巡检自动归因：GitHub PR #142 门禁通过事件。',
            evidence: [
              { speaker: 'GitHub · PR #142', time: '12-08 18:05', text: 'ApproveReq 同时校验 expected_version 与 sha256(channel|identity|version|body)，38/38 状态机单测全绿。' }
            ]
          },
          {
            id: 'ev-ut-1208-2',
            date: '12-08',
            dayLabel: '周二',
            time: '19:05',
            category: 'dynamic',
            title: '宋明反馈低配容器 acp-probe 偶发 3.2s 超时，建议评估调至 5000ms',
            summary: 'Issue #148 待确认放宽阈值是否会撞上现有探活告警窗口。',
            source: 'GitHub · Issue #148',
            hasChat: false,
            attribution: '巡检自动归因：来自 GitHub Issue #148 运维侧评论。',
            evidence: [
              { speaker: '宋明（运维对接）', time: '12-08 19:05', text: '低配容器冷启拉起进程偶发 3.2s 超时，我明天上午核对一下告警规则，看 probe_timeout_ms 从 3000ms 调到 5000ms 会不会撞上探活窗口。' }
            ]
          },
          {
            id: 'ev-ut-1206-1',
            date: '12-06',
            dayLabel: '周日',
            time: '16:30',
            category: 'decision',
            title: '确立 Mac 离线 60s 由 VPS 兜底接管，回归后自动触发 D23 工作区复核',
            summary: '保障外出时任务不中断，回到工位自动列出复核期变更文件而不静默回滚。',
            source: '架构评审纪要',
            channel: '架构评审 · v0.30 容灾方案',
            hasChat: false,
            attribution: '巡检自动归因：架构评审纪要关键决策沉淀。',
            evidence: [
              { speaker: '架构评审纪要', time: '12-06 16:30', text: '达成一致：Mac 主席位优先；离线超 60s 后由 VPS 兜底节点接手并标注远端提交范围，Mac 回归自动跑 D23 交叉复核。' }
            ]
          }
        ],
        patrol: {
          updatedAt: '8 分钟前',
          status: '最新',
          agent: 'claude · Haiku 5.5（关工具）',
          sources: [
            { label: 'GitHub Studio/ut-core', count: 16, kind: 'github' },
            { label: '飞书「核心引擎协作群」', count: 31, kind: 'feishu' },
            { label: '邮件标签 ut-core', count: 4, kind: 'mail' }
          ],
          sections: [
            {
              key: 'progress',
              title: '态势与进展',
              tone: 'online',
              items: [
                {
                  text: 'PR #397 CI 4/4 全绿；PR #142 发件箱哈希锁 38/38 单测通过。',
                  cites: ['GitHub Studio/ut-core#397', 'crates/ut-hub/src/outbox.rs:118']
                }
              ]
            },
            {
              key: 'drift',
              title: '口径差异与卡点',
              tone: 'pending',
              items: [
                {
                  text: '林岚追问周四发版是否带离线重试，docs/release-plan.md 仍写下周二。',
                  cites: ['飞书 · 核心引擎协作群 16:05', 'docs/release-plan.md:42']
                }
              ]
            }
          ],
          waitingOn: [],
          decisions: [
            { date: '12-09', text: '桌面端采用 0px 细线网格 + 零铆钉，仅在浮起交互控件使用 Liquid Glass。', cite: '飞书 · 核心引擎协作群 12-09 20:15' }
          ]
        },
        actions: [
          { id: 'act-core-test', label: '跑回归', cmd: 'cargo test --workspace --offline', node: 'Mac', desc: '在当前 worktree 跑核心单元测试' },
          { id: 'act-core-patrol', label: '立即巡检', cmd: 'ut patrol --project ut-core', node: 'Hub', desc: '重读 GitHub / 飞书群 / 邮件源并刷新档案' }
        ]
      }
    ];

    var threads = {
      'main': {
        id: 'main',
        projectId: null,
        title: '今日 · 主对话',
        role: 'main',
        agent: 'agy',
        model: 'agy:carbon-high',
        ctxPct: 38,
        status: 'idle',
        branch: null,
        worktree: null,
        snapshotRef: 'refs/ut/snap/main/e14/8',
        progress: {
          goal: '晨间跨项目分拣、日常陪伴与长期写作规则沉淀',
          done: '已生成 12月10日早报（含 3 项必回、2 项到期催办与今日一卦）',
          next: '拍板 ut-core 发版口径与星海备忘录 v2 底线条款'
        },
        artifacts: [
          {
            id: 'art-main-briefing',
            kind: 'briefing',
            name: '12月10日 · 今日早报',
            title: '今日早报 · 12月10日 周四',
            turn: '07:55 例行早报',
            updatedAt: '07:55',
            summary: '今日重点与必回 (3) · 项目异动 · 到期该催 (2) · 今日一卦与功课留意'
          },
          {
            id: 'art-main-daily',
            kind: 'html',
            name: 'daily-overview.html',
            title: '晨间跨项目巡检对照页',
            turn: 'Turn #1 产出',
            updatedAt: '09:12',
            summary: '跨项目晨间拍板对照网页 · 直接在活页 WebView 浏览',
            html: dailyHtml
          }
        ],
        files: [],
        messages: [
          {
            id: 'm-main-brief',
            kind: 'assistant',
            author: 'UnTread · 07:55 早报',
            time: '07:55',
            text: '**《12月10日 · 早报》已就绪。** 今天有 **3 处必回**（ut-core 发版口径、星海备忘录 v2 底线、周牧压测清单），**2 项到期该催**；`ops-playbook` 昨晚至今无异动未刷屏。\n\n今日一卦为《水风井》之《水天需》——配你正在练的功课「做决定前先停半拍，不替对方把话说满」，右侧活页已完整展开，点击任意项可直接代拟回复或转入线程：',
            artifactAnchors: [
              { artifactId: 'art-main-briefing', label: '《12月10日 · 今日早报》', meta: '3 必回 · 2 到期催办 · 今日一卦' }
            ],
            tools: [
              {
                id: 'tc-main-1',
                name: 'untread.morning_briefing',
                summary: '汇总 12 个项目异动（4 项需关注）、5 条待定夺、2 条到期催办与今日 lens_day',
                badge: '12 项目 · 140ms',
                input: '{"date":"2026-12-10","include_private_lens":true,"quiet_unchanged":true}',
                output: 'ut-core: delta | xinghai-mou: v2 arrived | ops-playbook: quiet | lens_day: 水风井->水天需'
              }
            ]
          },
          {
            id: 'm-main-1',
            kind: 'user',
            time: '09:12',
            text: '早报收到了。今天先把 S1 桌面端活页和星海备忘录 v2 批注两条线推下去，其他先不铺开。'
          },
          {
            id: 'm-main-2',
            kind: 'assistant',
            author: 'agy · Gemini 4 Carbon (High)',
            time: '09:13',
            text: '好，今天就收在这几条关键线上：\n- **UnTread v0.30 / S1 桌面端收口方案**：已派 `live-ops`（已完成）与 `proto-v4`（运行中）两个子任务并行推进，PR #397 当前 CI 4/4 全绿。\n- **星海战略合作 / v2 备忘录**：已在不改动原件前提下做好 5 处批注副本与战略推演 HTML，等你过目后决定回复口径。\n\n另外，你近两天两次纠正「**先给结论、字少、别用比喻**」，已整理成一条 **规则候选卡（S28）** 放在「今日 › 待你定夺」（共 5 项），点一下就能收进长期规则。',
            artifactAnchors: [
              { artifactId: 'art-main-daily', label: 'daily-overview.html', meta: '跨项目晨间对照网页' }
            ]
          }
        ]
      },
      't-core-pin': {
        id: 't-core-pin',
        projectId: 'ut-core',
        pinned: true,
        title: '架构与技术债巡检',
        role: 'main',
        agent: 'agy',
        model: 'agy:carbon-high',
        ctxPct: 28,
        status: 'idle',
        branch: 'main',
        worktree: null,
        pr: null,
        ci: 'CI 4/4 ✓',
        snapshotRef: 'refs/ut/snap/t-core-pin/e14/4',
        progress: {
          goal: '常驻架构与技术债扫描（代码即事实），定期刷新架构清单并拆出可执行债单',
          done: '已完成本轮 ut-hub / ut-client 模块依赖边界复核，零循环依赖',
          next: '等待 S1 合入后重跑一次模块耦合扫描'
        },
        artifacts: [hashLockRfcDoc],
        files: [],
        messages: [
          {
            id: 'm-pin-1',
            kind: 'assistant',
            author: 'agy · 常驻架构巡检',
            time: '昨天 18:30',
            text: '本轮常驻架构扫描结论（直接基于代码事实）：\n- `crates/ut-hub` 与 `crates/ut-node` 协议边界清晰，发件箱哈希锁已收口在单一模块。\n- 待清技术债 1 条：`acp_bridge.rs` 的探针超时配置仍为硬编码常量，已建 Issue #148 跟踪。',
            artifactAnchors: [
              { artifactId: 'art-doc-rfc', label: 'hash-lock-rfc.md', meta: '协议规格书' }
            ]
          }
        ]
      },
      't-core-1': {
        id: 't-core-1',
        projectId: 'ut-core',
        title: 'S1 桌面端收口方案',
        role: 'main',
        agent: 'agy',
        model: 'agy:carbon-high',
        ctxPct: 64,
        status: 'running',
        branch: 's1/artifact-stage',
        worktree: '.ut-work/wt-s1-stage',
        pr: 'PR #397',
        ci: 'CI 4/4 ✓',
        snapshotRef: 'refs/ut/snap/t-core-1/e14/12',
        steps: [
          { title: '收敛单树工作台 0px 细线网格与 Liquid Glass 浮起动词', status: 'done', dur: '2m10s' },
          { title: '并行派发 live-ops 节点恢复与 proto-v4 叙事时间线子任务', status: 'done', dur: '1m55s' },
          { title: '跑真机回归门禁与 leak-guard', status: 'in_progress', dur: '1m42s' },
          { title: '汇总 QA 4 步截图与延迟报告等待周四签收', status: 'pending', dur: '' }
        ],
        progress: {
          goal: '落齐发件箱 SHA-256 内容哈希锁、协调 2 个并行 Worker 子任务并完成 QA 4 步截图与延迟基准 HTML 验收',
          done: '38/38 单测全绿，live-ops 子任务已完工，QA 4 步截图与 2 份独立 HTML 网页产物均已就绪',
          next: '等待 proto-v4 子任务与真机回归门禁跑完，拍板后批准 #ob-1 同步周四窗口口径'
        },
        artifacts: coreArtifacts,
        files: [
          {
            path: 'crates/ut-hub/src/outbox.rs',
            added: 28,
            removed: 7,
            hunks: [
              { type: 'hunk', text: '@@ -112,11 +112,24 @@ pub fn approve_outbox(tx: &Transaction, req: ApproveReq) -> Result<OutboxReceipt> {' },
              { type: 'ctx', ln: 112, text: '     let row = load_outbox_row(tx, &req.outbox_id)?;' },
              { type: 'del', ln: 113, text: '-    if row.draft_version != req.expected_version {' },
              { type: 'del', ln: 114, text: '-        return Err(OutboxErr::VersionMismatch);' },
              { type: 'add', ln: 113, text: '+    let actual_hash = sha256_hex(&row.body);' },
              { type: 'add', ln: 114, text: '+    if actual_hash != req.content_hash || row.draft_version != req.expected_version {' },
              { type: 'add', ln: 115, text: '+        return Err(OutboxErr::HashLockMismatch {' },
              { type: 'add', ln: 116, text: '+            latest_version: row.draft_version,' },
              { type: 'add', ln: 117, text: '+            latest_hash: actual_hash,' },
              { type: 'add', ln: 118, text: '+        });' },
              { type: 'ctx', ln: 119, text: '     }' },
              { type: 'add', ln: 120, text: '+    record_audit_seal(tx, &row.id, &actual_hash, req.identity);' },
              { type: 'ctx', ln: 121, text: '     enqueue_delivery(tx, &row)' }
            ]
          },
          {
            path: 'crates/ut-client/src/outbox_state.rs',
            added: 14,
            removed: 4,
            hunks: [
              { type: 'hunk', text: '@@ -64,8 +64,14 @@ impl OutboxDraftState {' },
              { type: 'ctx', ln: 64, text: '     pub fn mark_edited(&mut self, next_body: String) {' },
              { type: 'del', ln: 65, text: '-        self.body = next_body;' },
              { type: 'add', ln: 65, text: '+        self.body = next_body;' },
              { type: 'add', ln: 66, text: '+        self.content_hash = compute_sha256(&self.body);' },
              { type: 'add', ln: 67, text: '+        self.preflight_passed = false;' },
              { type: 'ctx', ln: 68, text: '     }' }
            ]
          },
          {
            path: 'crates/ut-client/src/stage_webview.rs',
            added: 6,
            removed: 1,
            hunks: [
              { type: 'hunk', text: '@@ -31,5 +31,10 @@ pub fn mount_artifact_webview(frame: &mut StagePane, html: &str) {' },
              { type: 'del', ln: 31, text: '-    open_in_external_browser(html);' },
              { type: 'add', ln: 31, text: '+    let cfg = WebViewConfig::standalone_viewport(frame.width());' },
              { type: 'add', ln: 32, text: '+    frame.mount_wkwebview_srcdoc(html, cfg);' },
              { type: 'add', ln: 33, text: '+    frame.enable_viewport_lens([Lens::Fluid, Lens::Desktop1280, Lens::Mobile390]);' },
              { type: 'ctx', ln: 34, text: ' }' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-c1-1',
            kind: 'user',
            time: '15:40',
            text: '给 outbox 加上内容哈希锁并补齐周四切换清单；跑一遍 ego-browser QA 巡检留 4 步截图，再把暖会话延迟基准和门户草案做成独立网页，我直接在右侧活页看。'
          },
          {
            id: 'm-c1-2',
            kind: 'assistant',
            author: 'agy · Mac 主席位',
            time: '15:44',
            text: '已完成 `ut-hub` 与 `ut-client` 的双端哈希锁改造（38/38 单测通过），并整理协议 RFC 与周四切换门禁清单：',
            tools: [
              {
                id: 'tc-c1-1',
                name: 'edit_file',
                summary: 'crates/ut-hub/src/outbox.rs 等 3 个文件 · 补齐 content_hash 校验与活页 WebView 挂载',
                badge: '+48 -12',
                file: 'crates/ut-hub/src/outbox.rs',
                input: 'path="crates/ut-hub/src/outbox.rs", hunk=approve_outbox',
                output: '已写入并触发本地快照 refs/ut/snap/t-core-1/e14/12'
              },
              {
                id: 'tc-c1-2',
                name: 'run_command',
                summary: 'cargo test -p ut-hub outbox --offline',
                badge: '38 passed · 1.4s',
                input: 'cargo test -p ut-hub outbox --offline',
                output: 'test result: ok. 38 passed; 0 failed; 0 ignored; finished in 1.42s'
              }
            ],
            artifactAnchors: [
              { artifactId: 'art-doc-cutover', label: 'cutover-checklist.md', meta: '周四切换清单 · 4 节' },
              { artifactId: 'art-doc-rfc', label: 'hash-lock-rfc.md', meta: '协议规格书' }
            ]
          },
          {
            id: 'm-c1-3',
            kind: 'assistant',
            author: 'agy · Mac 主席位',
            time: '15:46',
            text: '已完成 `ego-browser` 4 步端到端 UI 巡检截帧（配对初始态 → 哈希锁校验 → 夜间对比度 → 终态绿灯），以及 2 份完整比例独立 HTML 网页产物。点击下方任意缩略图或产物锚点，即可在右侧活页直接检视：',
            tools: [
              {
                id: 'tc-c1-3',
                name: 'ego-browser',
                summary: 'capture_flow (4 screenshots)',
                badge: '1.8s',
                input: 'flow=["pair_init","outbox_hash","dark_contrast","final_pass"], viewport="1280x800"',
                output: 'captured 4 frames · 0 console errors · contrast AA/AAA pass',
                screenshotArtifactId: 'art-shots-qa'
              }
            ],
            artifactAnchors: [
              { artifactId: 'art-html-latency', label: 'latency-prewarm-report.html', meta: '完整网页产物' },
              { artifactId: 'art-html-portal', label: 'project-portal-mock.html', meta: '独立门户草案' }
            ]
          }
        ]
      },
      't-core-1-w1': {
        id: 't-core-1-w1',
        projectId: 'ut-core',
        parentId: 't-core-1',
        title: 'live-ops: 节点恢复',
        workerBadge: 'Neon High · ✓ 2m',
        role: 'worker',
        agent: 'agy',
        model: 'agy:neon-high',
        ctxPct: 41,
        status: 'done',
        branch: 's1/live-ops-recover',
        worktree: '.ut-work/wt-t3-4c18',
        pr: 'PR #395',
        ci: 'CI 4/4 ✓',
        snapshotRef: 'refs/ut/snap/t-core-1-w1/e14/6',
        progress: {
          goal: '验证 Mac 节点从休眠唤醒后的 Noise NK 自动重连与暖会话恢复',
          done: '已补齐 6 条断线重连回归用例并输出切换演练清单，耗时 2m',
          next: '已回告主线程 S1 桌面端收口方案'
        },
        artifacts: [cutoverChecklistDoc],
        files: [
          {
            path: 'crates/ut-node/src/reconnect.rs',
            added: 22,
            removed: 4,
            hunks: [
              { type: 'hunk', text: '@@ -88,6 +88,16 @@ pub async fn restore_warm_session(node: &mut NodeCtx) -> Result<()> {' },
              { type: 'del', ln: 88, text: '-    node.reset_all_lanes();' },
              { type: 'add', ln: 88, text: '+    // 仅重放未确认帧，保留暖会话上下文' },
              { type: 'add', ln: 89, text: '+    node.replay_unacked_frames().await?;' },
              { type: 'add', ln: 90, text: '+    node.verify_noise_epoch().await?;' },
              { type: 'ctx', ln: 91, text: '     Ok(())' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-w1-sub-1',
            kind: 'assistant',
            author: 'agy · Gemini 4 Neon (High) · 子任务',
            time: '15:48',
            text: '已完成休眠唤醒场景下的 Noise NK 重连压测与回归补丁（`crates/ut-node/src/reconnect.rs` +22 -4），6 条回归全绿，已回告主线程 `S1 桌面端收口方案`。',
            tools: [
              {
                id: 'tc-w1-sub',
                name: 'run_command',
                summary: 'cargo test -p ut-node reconnect --offline',
                badge: '6 passed · 0.9s',
                file: 'crates/ut-node/src/reconnect.rs',
                input: 'cargo test -p ut-node reconnect --offline',
                output: 'test result: ok. 6 passed; 0 failed; finished in 0.88s'
              }
            ],
            artifactAnchors: [
              { artifactId: 'art-doc-cutover', label: 'cutover-checklist.md', meta: '切换演练清单' }
            ]
          }
        ]
      },
      't-core-1-w2': {
        id: 't-core-1-w2',
        projectId: 'ut-core',
        parentId: 't-core-1',
        title: 'proto-v4: 叙事时间线',
        workerBadge: 'Neon High · ● 运行中 1m15s · wt:t3-9a2f',
        role: 'worker',
        agent: 'agy',
        model: 'agy:neon-high',
        ctxPct: 52,
        status: 'running',
        branch: 's1/proto-v4-stage',
        worktree: '.ut-work/wt-t3-9a2f',
        pr: 'PR #397',
        ci: 'CI 3/4 …',
        snapshotRef: 'refs/ut/snap/t-core-1-w2/e14/9',
        steps: [
          { title: '接入早报、项目追踪与复盘/起卦数据模型', status: 'done', dur: '34s' },
          { title: '渲染 0px 细线六爻盘面与 .docx 条款批注预览', status: 'done', dur: '28s' },
          { title: '跑无外链校验与 leak-guard 回归检查', status: 'in_progress', dur: '13s' },
          { title: '同步至本地 prototypes 目录并回告主线程', status: 'pending', dur: '' }
        ],
        progress: {
          goal: '在独立 worktree wt:t3-9a2f 中完成叙事时间线与活页交互打磨及门禁验证',
          done: '已完成早报、追踪、复盘与起卦活页渲染',
          next: '正在执行无外链与 leak-guard 校验（1m15s）'
        },
        artifacts: [coreArtifacts[0], coreArtifacts[2]],
        files: [
          {
            path: 'crates/ut-client/src/stage_holistic.rs',
            added: 64,
            removed: 8,
            hunks: [
              { type: 'hunk', text: '@@ -14,5 +14,15 @@ pub fn render_stage_pane(route: &Route, ctx: &StageCtx) -> Element {' },
              { type: 'add', ln: 15, text: '+    match route {' },
              { type: 'add', ln: 16, text: '+        Route::Today => render_morning_briefing(ctx),' },
              { type: 'add', ln: 17, text: '+        Route::Reflect(Mode::Divination) => render_liuyao_chart(ctx),' },
              { type: 'add', ln: 18, text: '+        _ => render_artifact_stage(ctx),' },
              { type: 'add', ln: 19, text: '+    }' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-w2-sub-1',
            kind: 'assistant',
            author: 'agy · Gemini 4 Neon (High) · 子任务 (wt:t3-9a2f)',
            time: '15:52',
            streaming: true,
            text: '正在独立 worktree `wt:t3-9a2f` 中执行活页舞台打磨与回归检查：\n- 已对齐 0px 细线网格、Liquid Glass 浮起控件与零铆钉约束；\n- 正在运行 `leak-guard.sh` 与离线交互验收，完成后自动回告主线程。',
            tools: [
              {
                id: 'tc-w2-sub',
                name: 'edit_file',
                summary: 'crates/ut-client/src/stage_holistic.rs · 接入早报/复盘/起卦活页路由',
                badge: '+64 -8',
                file: 'crates/ut-client/src/stage_holistic.rs',
                input: 'path="crates/ut-client/src/stage_holistic.rs", route=Today|Reflect',
                output: '已写入本地 worktree wt:t3-9a2f，正在运行校验…'
              }
            ]
          }
        ]
      },
      't-core-2': {
        id: 't-core-2',
        projectId: 'ut-core',
        title: 'ACP 兜底复核与探针加固',
        role: 'review',
        agent: 'claude-agent-acp',
        model: 'claude:opus-5.5',
        ctxPct: 46,
        status: 'review',
        branch: 'fix/acp-probe-timeout',
        worktree: '.ut-work/wt-acp-probe',
        pr: 'PR #392',
        ci: 'CI 4/4 ✓',
        fallbackRange: 'a8c41f0..e3b9204',
        snapshotRef: 'refs/ut/snap/t-core-2/e13/5',
        progress: {
          goal: '昨晚 Mac 离线期间由 VPS 兜底修复 ACP 探针超时退避；Mac 回来后由 agy 完成 D23 复核',
          done: 'Claude Code 完成 3 处改动并推送远端；agy 正常模式复核通过',
          next: '等待你在「等你」里收下 D23 复核结论（附 1 个复核期新增未跟踪文件审计）'
        },
        artifacts: [hashLockRfcDoc],
        files: [
          {
            path: 'crates/ut-node/src/acp_bridge.rs',
            added: 19,
            removed: 5,
            hunks: [
              { type: 'hunk', text: '@@ -204,7 +204,15 @@ pub async fn run_probe(bin: &Path) -> ProbeResult {' },
              { type: 'del', ln: 204, text: '-    let timeout = Duration::from_millis(3000);' },
              { type: 'add', ln: 204, text: '+    let timeout = Duration::from_millis(5000);' },
              { type: 'add', ln: 205, text: '+    // D14: 探针实测通了才算恢复，不按时间盲猜' },
              { type: 'ctx', ln: 206, text: '     let child = spawn_acp_stdio(bin)?;' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-c2-1',
            kind: 'assistant',
            author: 'claude-agent-acp · VPS 兜底 (a8c41f0..e3b9204)',
            time: '昨晚 23:18',
            text: 'Mac 心跳超时 60s 后由 VPS 兜底席位接手。已从远端拉起 worktree，将探针退避窗口调整为指数退避并锁定错误指纹熔断（连续 5 次同指纹才出卡）。改动已推送至 `fix/acp-probe-timeout`。',
            tools: [
              {
                id: 'tc-c2-1',
                name: 'git_push',
                summary: '推送 VPS 兜底改动 a8c41f0..e3b9204 供 Mac 回来复核',
                badge: '+19 -5',
                file: 'crates/ut-node/src/acp_bridge.rs',
                input: 'git push origin fix/acp-probe-timeout',
                output: 'a8c41f0..e3b9204  fix/acp-probe-timeout -> fix/acp-probe-timeout'
              }
            ]
          },
          {
            id: 'm-c2-2',
            kind: 'assistant',
            author: 'agy · D23 正常模式复核',
            time: '今天 08:45',
            text: 'Mac 主席位恢复后已完成 `a8c41f0..e3b9204` 全量复核：逻辑无误、边界完整，结论已发至「等你」队列。注意节点复核前后比对发现工作区新增 1 个未跟踪调试文件 `tmp/probe-trace.log`（按 D23 已记录在复核卡，不判失败、未回滚）。'
          }
        ]
      },
      't-core-3': {
        id: 't-core-3',
        projectId: 'ut-core',
        title: '流式 Markdown 中文标点修复',
        role: 'main',
        agent: 'agy',
        status: 'done',
        branch: 'fix/md-cjk-bold',
        worktree: null,
        snapshotRef: 'refs/ut/snap/t-core-3/e14/3',
        progress: {
          goal: '修复 pulldown-cmark 流式输出中中文引号紧挨 ** 加粗失效问题',
          done: '补齐边界补丁与 12 条回归用例，已合入',
          next: '无'
        },
        artifacts: [],
        files: [
          {
            path: 'crates/ut-client/src/md_fix.rs',
            added: 11,
            removed: 2,
            hunks: [
              { type: 'hunk', text: '@@ -38,5 +38,11 @@ pub fn patch_streaming_markdown(src: &str) -> String {' },
              { type: 'add', ln: 39, text: '+    // §5.3: 处理中文标点紧挨 ** 的 CommonMark 侧翼边界' },
              { type: 'add', ln: 40, text: '+    let out = insert_zwsp_cjk_bold_boundary(src);' },
              { type: 'ctx', ln: 41, text: '     close_unclosed_fences(&out)' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-c3-1',
            kind: 'assistant',
            author: 'agy · Mac 主席位',
            time: '昨天 19:10',
            text: '已修复中文标点紧挨 `**` 的流式边界，并只重解析尾部活跃块，12 条单测全绿。'
          }
        ]
      },
      't-web-1': {
        id: 't-web-1',
        projectId: 'studio-web',
        title: '官网首屏水墨留白与双主题适配',
        role: 'main',
        agent: 'agy',
        status: 'running',
        branch: 'feat/porcelain-landing',
        worktree: '.ut-work/wt-porcelain',
        snapshotRef: 'refs/ut/snap/t-web-1/e14/7',
        progress: {
          goal: '对齐 VISUAL-SPEC v1.1 双主题变量并拍板首屏宣传视频去留',
          done: '完成双主题 token 替换，首屏预览 HTML 已就绪',
          next: '等你回答首屏是否保留宣传视频的询问卡（w-3）'
        },
        artifacts: [
          {
            id: 'art-web-portal',
            kind: 'html',
            name: 'landing-preview.html',
            title: 'UnTread Studio 官网首屏交互预览',
            turn: 'Turn #2 产出',
            updatedAt: '14:16',
            summary: '完整独立双主题落地页预览 · 支持桌面/手机视口切换',
            html: portalHtml
          }
        ],
        files: [
          {
            path: 'src/styles/tokens.css',
            added: 18,
            removed: 16,
            hunks: [
              { type: 'hunk', text: '@@ -12,6 +12,8 @@ :root[data-theme="dark"] {' },
              { type: 'del', ln: 12, text: '-  --specular-top: inset 0 1px 0 rgba(255,255,255,0.04);' },
              { type: 'add', ln: 12, text: '+  --specular-top: inset 0 1px 0 rgba(255,255,255,0.06);' },
              { type: 'add', ln: 13, text: '+  --accent: #63ACE0;' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-w1-1',
            kind: 'user',
            time: '14:10',
            text: '按 VISUAL-SPEC v1.1 把暗色顶边微光提亮到 6%，把首屏预览做出来给我看。'
          },
          {
            id: 'm-w1-2',
            kind: 'assistant',
            author: 'agy · Mac 主席位',
            time: '14:16',
            text: '已调高暗色 `--specular-top` 至 6% 并产出完整独立预览页。发现旧版 4.2 MB 视频会让首屏掉到 1.4 s，已在「等你」挂了一张询问卡等你拍板是否替换成纯交互卡片。',
            artifactAnchors: [
              { artifactId: 'art-web-portal', label: 'landing-preview.html', meta: '完整网页产物' }
            ],
            tools: [
              {
                id: 'tc-w1-1',
                name: 'edit_file',
                summary: 'src/styles/tokens.css · 调整暗色微光与清霁主色',
                badge: '+18 -16',
                file: 'src/styles/tokens.css',
                input: 'tokens.css -> dark theme specular 0.06',
                output: '编译通过，landing-preview.html 已刷新至活页 WebView'
              }
            ]
          }
        ]
      },
      't-web-2': {
        id: 't-web-2',
        projectId: 'studio-web',
        title: '轻量分拣页静态构建检查',
        role: 'triage',
        agent: 'agy',
        status: 'idle',
        branch: 'feat/porcelain-landing',
        worktree: null,
        snapshotRef: 'refs/ut/snap/t-web-2/e14/2',
        progress: {
          goal: '按轻活角色 triage 检查静态资源体积与断链',
          done: '静态产物检查通过（当前被指派给 agy，已按 D22 标出原生工具未关）',
          next: '可随时切回 claude-agent-acp 关闭原生工具'
        },
        artifacts: [],
        files: [],
        messages: [
          {
            id: 'm-w2-1',
            kind: 'assistant',
            author: 'agy · 轻活角色 triage（D22 原生工具未关）',
            time: '13:30',
            text: '已完成 18 个静态文件体积校验，未发现外链 CDN 依赖。提示：当前轻活角色指向 `agy`，按 D22 原生工具未关；如需零工具隔离可点击下方选择器切回 `claude-agent-acp`。'
          }
        ]
      },
      't-xinghai-1': {
        id: 't-xinghai-1',
        projectId: 'xinghai-mou',
        title: '星海合作备忘录 v2 风险批注与底线推演',
        role: 'main',
        agent: 'claude-agent-acp',
        model: 'claude:opus-5.5',
        ctxPct: 74,
        status: 'idle',
        branch: null,
        worktree: null,
        snapshotRef: 'refs/ut/snap/t-xinghai-1/e14/5',
        progress: {
          goal: '核对陈默发来的星海合作备忘录 v2，在不改动原件前提下产出逐条批注副本与三套谈判退路推演',
          done: '已生成星海合作备忘录-批注版.docx（原件 SHA-256 未改动）与合作战略推演.html',
          next: '审阅 3.2 排他期与 5.4 违约金两条高风险批注，确认后在发件箱发出回复'
        },
        artifacts: [xinghaiDocxArt, xinghaiHtmlArt],
        files: [],
        messages: [
          {
            id: 'm-xh-1',
            kind: 'user',
            time: '15:02',
            text: '陈默刚发来星海合作备忘录 v2，帮我对照 12-08 拍板的底线逐条做批注，别动原件，再出一页三套方案推演给我看。'
          },
          {
            id: 'm-xh-2',
            kind: 'assistant',
            author: 'claude · Opus 5.5',
            time: '15:18',
            text: '已核完 `contracts/星海合作备忘录-v2.docx`（原件 SHA-256 `4e9a7c2b10f8d3a1` 保持未改动），另存了批注副本并做出三套退路推演：\n- **两处高风险红线**：第 3.2 条仍写 **18 个月全行业排他**（超出 6 个月底线），第 5.4 条为 **单方 3 倍违约金 + 全部间接损失**。\n- **两处中风险隐患**：第 6.1 条主观满意验收、第 7.3 条「及使用的」字眼会把既有内部工具链卷入共有 IP。\n\n右侧活页可直接逐条查看批注与修改退路，或切到推演页对比 A/B/C 三套口径：',
            tools: [
              {
                id: 'tc-xh-1',
                name: 'office.annotate_docx',
                summary: '读取 contracts/星海合作备忘录-v2.docx → 输出副本批注版（5 处批注）',
                badge: '原件未改动 ✓',
                input: '{"src":"contracts/星海合作备忘录-v2.docx","out":"contracts/星海合作备忘录-批注版.docx","preserve_original":true}',
                output: 'sha256_verified=4e9a7c2b10f8d3a1 | annotations=5 (2 high, 2 medium, 1 low)'
              }
            ],
            artifactAnchors: [
              { artifactId: 'art-docx-xinghai', label: '星海合作备忘录-批注版.docx', meta: '5 处条款批注 · 原件未改动 ✓' },
              { artifactId: 'art-html-xinghai', label: '合作战略推演.html', meta: '三套方案交互推演' }
            ]
          }
        ]
      },
      't-ops-1': {
        id: 't-ops-1',
        projectId: 'ops-playbook',
        title: 'VPS 原子切换与回滚演练清单',
        role: 'main',
        agent: 'agy',
        status: 'done',
        branch: 'main',
        worktree: null,
        snapshotRef: 'refs/ut/snap/t-ops-1/e14/4',
        progress: {
          goal: '核对 shadow 副本切换脚本与 15 秒看门狗回滚日志',
          done: '两次演练全部通过，记录已归档',
          next: '无'
        },
        artifacts: [cutoverChecklistDoc],
        files: [
          {
            path: 'deploy/rollout-check.sh',
            added: 9,
            removed: 1,
            hunks: [
              { type: 'hunk', text: '@@ -58,4 +58,11 @@ verify_watchdog() {' },
              { type: 'add', ln: 59, text: '+  if ! wait_for_log "hub up" 15; then' },
              { type: 'add', ln: 60, text: '+    echo "ROLLBACK_FROM=$NEXT_REL" >&2' },
              { type: 'add', ln: 61, text: '+    switch_symlink "$PREV_REL"' },
              { type: 'add', ln: 62, text: '+  fi' }
            ]
          }
        ],
        messages: [
          {
            id: 'm-o1-1',
            kind: 'assistant',
            author: 'agy · Mac 主席位',
            time: '11:18',
            text: '已在副本目录完成两轮 `--shadow` 切换与回滚演练，切换耗时 10.8 s，未连线上飞书长连接。',
            artifactAnchors: [
              { artifactId: 'art-doc-cutover', label: 'cutover-checklist.md', meta: '切换演练清单' }
            ]
          }
        ]
      }
    };

    var outbox = [
      {
        id: 'ob-xinghai-1',
        projectId: 'xinghai-mou',
        laneId: 't-xinghai-1',
        identity: 'owner',
        channel: '邮件 · 星海合作备忘录',
        target: '收件人：陈默（星海合作方）、抄送：林岚',
        title: '回复陈默：坚守 6 个月排他与违约对等底线',
        originalBody: '陈默好，v2 批注版已看完，附件标了 5 处具体修改。核心就两处底线：排他期我们上限是 6 个月（可附同等条件优先续约权），违约上限需按实付金额 100% 双方对等封顶，不走「先签后补协议」。这两处定下，其余条款本周就能签；若贵司暂难调整，可先签 4 周无排他小试点。',
        body: '陈默好，v2 批注版已看完，附件标了 5 处具体修改。核心就两处底线：排他期我们上限是 6 个月（可附同等条件优先续约权），违约上限需按实付金额 100% 双方对等封顶，不走「先签后补协议」。这两处定下，其余条款本周就能签；若贵司暂难调整，可先签 4 周无排他小试点。',
        version: 1,
        status: 'queued_unsent',
        preflight: null,
        cites: ['邮件 · 星海合作备忘录 14:48', '飞书 · 法务与商务内部群 12-08 19:20', 'contracts/星海合作备忘录-批注版.docx'],
        createdAt: '15:24'
      },
      {
        id: 'ob-hd-1',
        projectId: 'huadong-delivery',
        laneId: null,
        identity: 'owner',
        channel: '飞书群 · 华东现场交付群',
        target: '许航、周牧、林岚（华东现场交付群）',
        title: '拍板：B2 线今晚先回退 v2.4.1 保明早联合拷机',
        originalBody: '按稳妥方案走：许航今晚先把 B2 线回退到 v2.4.1，确保明早 8 点联合拷机准时启动；周牧明天白天把心跳阈值改为可配置并按 2s 网闸周期做好离线回归，不连夜在现场热更。',
        body: '按稳妥方案走：许航今晚先把 B2 线回退到 v2.4.1，确保明早 8 点联合拷机准时启动；周牧明天白天把心跳阈值改为可配置并按 2s 网闸周期做好离线回归，不连夜在现场热更。',
        version: 1,
        status: 'queued_unsent',
        preflight: null,
        cites: ['飞书 · 华东现场交付群 17:12（许航报障）', '现场交接记录 · 12-09 网闸周期变更'],
        createdAt: '17:26'
      },
      {
        id: 'ob-1',
        projectId: 'ut-core',
        laneId: 't-core-1',
        identity: 'owner',
        channel: '飞书群 · 核心引擎协作群',
        target: '核心引擎协作群（林岚、周牧等 6 人）',
        title: '同步周四带离线重试发布口径',
        originalBody: '各位好，周四发布准备带上离线队列重试功能（PR #142 今晚就会合入），docs/release-plan.md 我也会同步更新为周四窗口；如果今晚回归测试出现任何异常情况，我们再考虑顺延到下周二。',
        body: '周四发布确认带上离线队列重试（PR #142 今晚合入），docs/release-plan.md 同步更新为周四窗口；如今晚回归有异常再顺延。',
        version: 2,
        status: 'queued_unsent',
        preflight: null,
        cites: ['飞书 · 核心引擎协作群 16:05（林岚提问）', 'GitHub Studio/ut-core#142', 'docs/release-plan.md:42'],
        createdAt: '16:12'
      },
      {
        id: 'ob-2',
        projectId: 'ut-core',
        laneId: 't-core-2',
        identity: 'bot',
        channel: 'GitHub 评论 · Studio/ut-core#148',
        target: 'Issue #148 讨论区',
        title: '回复低配容器探针超时调整方案',
        originalBody: '已经在低配容器复现 3.2s 偶发超时，准备把 probe_timeout_ms 默认改为 5000ms 并保留退避日志。',
        body: '已复现低配容器探针偶发 3.2s 波动，建议将 `probe_timeout_ms` 默认值调整为 `5000` 并保留退避重试日志，确认后提交补丁。',
        version: 1,
        status: 'queued_unsent',
        preflight: null,
        cites: ['GitHub Studio/ut-core#148', 'crates/ut-node/src/acp_bridge.rs:204'],
        createdAt: '15:50'
      }
    ];

    var miscEvents = [
      {
        id: 'ev-misc-1210',
        date: '12-10',
        dayLabel: '今天',
        time: '11:30',
        category: 'dynamic',
        projectId: null,
        title: '许航发来下周轮班与差旅报备表（待确认是否归入华东自动化交付）',
        summary: '未绑定具体项目；含下周三现场值守换班安排。',
        source: '飞书私聊 · 许航',
        channel: '飞书私聊 · 许航',
        hasChat: false,
        attribution: '巡检未强行归项：内容涉及人员排班与差旅，暂放在「其他零散事件」，你可一键归入对应项目或直接回复。',
        evidence: [
          { speaker: '许航（现场实施）', time: '12-10 11:30', text: '把下周的值守排班和差旅报备表发你过一眼，没问题的话我就按这个去订周日高铁票了。' }
        ],
        draftPreset: {
          identity: 'owner',
          channel: '飞书私聊 · 许航',
          target: '许航（现场实施）',
          title: '确认下周值守排班与差旅',
          body: '排班表看了没问题，周日票直接订即可，辛苦现场顶住这轮拷机。'
        }
      },
      {
        id: 'ev-misc-1208',
        date: '12-08',
        dayLabel: '周二',
        time: '15:05',
        category: 'dynamic',
        projectId: null,
        title: '年度开源基础设施圆桌主办方发来 12 月下旬发言邀请函',
        summary: '主题为「本地优先与端到端加密桌面协同」，尚未回复是否出席。',
        source: '邮件 · 行业圆桌会务组',
        channel: '邮件 · 年度开源圆桌发言邀请',
        hasChat: false,
        attribution: '巡检归类为外部零散动态，与当前三大主线项目无直接依赖。',
        evidence: [
          { speaker: '会务组联系人（外部）', time: '12-08 15:05', text: '诚邀您参与 12 月 22 日「本地优先与端到端加密工具」主题圆桌（45 分钟，线上可接入），如方便烦请本周五前确认。' }
        ],
        draftPreset: {
          identity: 'owner',
          channel: '邮件 · 年度开源圆桌发言邀请',
          target: '会务组联系人',
          title: '回复圆桌发言邀请',
          body: '感谢邀请。12 月下旬正值版本收口与现场交付窗口，这期先不安排发言了，后续有合适场次再约。'
        }
      }
    ];

    var todayItems = [
      {
        id: 'ti-1',
        kind: 'outbox',
        outboxId: 'ob-xinghai-1',
        projectId: 'xinghai-mou',
        tag: '待批外发 · 以我名义',
        tone: 'amber',
        title: '回复陈默：坚守 6 个月排他与违约对等底线',
        meta: '星海战略合作 · 邮件 · SHA-256 哈希锁定',
        status: 'pending'
      },
      {
        id: 'ti-2',
        kind: 'event',
        projectId: 'huadong-delivery',
        eventId: 'ev-hd-1210-1',
        tag: '现场紧急 · 无对话事件',
        tone: 'red',
        title: '许航报障：B2 线机械臂断连 3 次，需定夺今晚是否回退 v2.4.1',
        meta: '华东自动化交付 · 飞书现场交付群 17:12',
        status: 'pending'
      },
      {
        id: 'ti-3',
        kind: 'rule',
        waitingId: 'w-rule-1',
        projectId: null,
        tag: '规则候选 · S28',
        tone: 'normal',
        title: '收进长期规则：「先给结论、字少、别用比喻」',
        meta: '提炼自近两日 2 次改稿 · 仅写用户级配置',
        status: 'pending'
      }
    ];

    var todaySummary = {
      dateLabel: '12月10日 · 周四',
      verdict: '今天三条线里最急的是华东交付 B2 线（建议先回退 v2.4.1 保住明早 72 小时联合拷机，不要连夜热更）；其次是把星海备忘录 v2 的底线回复发给陈默，把选择权交回对方。UnTread v0.30 研发主线已全绿，确认完周四发版口径即可收口。',
      privateWhisper: '水风井 变 水天需 · 先固井壁再汲水；对外回复前停半拍，只写清底线与事实，不替对方把退路说满。'
    };

    var waiting = [
      {
        id: 'w-1',
        kind: 'approval_owner',
        whoMove: '等你拍板 · 底线 1（以我名义）',
        priority: 1,
        projectId: 'ut-core',
        outboxId: 'ob-1',
        title: '以我名义发往「核心引擎协作群」',
        summary: '同步周四带离线重试发布口径 · 哈希锁定待批',
        time: '16:12',
        status: 'pending'
      },
      {
        id: 'w-2',
        kind: 'outbox_bot',
        whoMove: '等你确认 · 机器人外发',
        priority: 2,
        projectId: 'ut-core',
        outboxId: 'ob-2',
        title: '以机器人名义评论 Studio/ut-core#148',
        summary: '建议将探针默认超时由 3s 调至 5s',
        time: '15:50',
        status: 'pending'
      },
      {
        id: 'w-4',
        kind: 'd23_review',
        whoMove: '复核结论待过目 · D23',
        priority: 3,
        projectId: 'ut-core',
        laneId: 't-core-2',
        title: 'VPS 兜底改动复核通过（a8c41f0..e3b9204）',
        summary: '复核通过 · 审计发现复核期新增 1 个未跟踪文件',
        executor: 'VPS 兜底 · claude-agent-acp',
        reviewer: 'Mac 主席位 · agy（正常模式）',
        range: 'a8c41f0..e3b9204',
        stats: '3 个文件 · +142 -38',
        verdict: '代码逻辑与测试均无问题，可保留合并。',
        auditChanged: true,
        auditFiles: ['tmp/probe-trace.log（未跟踪文件，复核期间写入）'],
        auditNote: '按 D23 规则：节点在复核前后比对 HEAD 与工作区，HEAD 未变，仅列出复核期间新增文件，不判失败、不自动回滚。',
        cites: ['crates/ut-node/src/acp_bridge.rs:204', 'refs/ut/snap/t-core-2/e13/5'],
        time: '08:45',
        status: 'pending'
      },
      {
        id: 'w-rule-1',
        kind: 'rule_candidate',
        whoMove: '规则候选卡 · S28',
        priority: 4,
        projectId: 'main',
        title: '收进长期规则：「先给结论、字少、别用比喻」',
        summary: '从你近两天 2 次纠正中提炼 · 仅写入用户级 UT 管理段，不碰任何仓库',
        ruleText: '对外草稿与日常汇报一律先给结论、少用修饰和比喻；不替对方把退路和备选方案一口气写满。',
        targetFile: '~/.config/untread/user-rules.md（UT 管理段 · 同步 agy / claude）',
        evidence: [
          '12-10 09:12 今日主对话：「简短列，别写套话。」',
          '12-08 19:24 星海备忘录初稿改稿：删去两段客套铺垫，直接写 6 个月排他上限。'
        ],
        cites: ['今日 · 主对话 09:12', '对外合作 · 星海备忘录 12-08'],
        time: '09:14',
        status: 'pending'
      }
    ];

    var briefing = {
      dateLabel: '12月10日 · 周四',
      generatedAt: '07:55',
      mustReply: [
        {
          id: 'br-1',
          person: '林岚',
          source: '飞书 · 核心引擎协作群 16:05',
          projectId: 'ut-core',
          threadId: 't-core-1',
          summary: '等确认周四发版是否带离线队列重试（docs/release-plan.md 口径滞后）',
          channel: '飞书群 · 核心引擎协作群',
          target: '林岚及核心引擎协作群',
          identity: 'owner',
          draftTitle: '确认周四发版带离线重试',
          draftBody: '确认周四发版带上离线队列重试（PR #142 已全绿），docs/release-plan.md 我同步更新，测试组按周四窗口排。'
        },
        {
          id: 'br-2',
          person: '陈默',
          source: '邮件 · 星海合作备忘录 v2 14:48',
          projectId: 'xinghai-mou',
          threadId: 't-xinghai-1',
          summary: '发来 v2 修订稿，仍写 18 个月排他与单方 3 倍违约金，试探「先签后补协议」',
          channel: '邮件 · 星海合作备忘录',
          target: '陈默（星海合作方）、抄送林岚',
          identity: 'owner',
          draftTitle: '回复星海备忘录 v2 两条底线',
          draftBody: '陈默好，v2 批注版已整理发附件。排他期上限 6 个月（可附优先续约权），违约金按实付 100% 双方对等封顶，不走先签后补协议。两处对齐本周即签。'
        },
        {
          id: 'br-3',
          person: '周牧',
          source: '飞书私聊 · 昨天 11:20',
          projectId: 'ut-core',
          threadId: 't-core-1-w1',
          summary: '压测已过但接口清单未发，发版前需核对最后 4 项参数',
          channel: '飞书私聊 · 周牧',
          target: '周牧（后端负责）',
          identity: 'owner',
          draftTitle: '核对 Noise NK 压测接口清单',
          draftBody: '周牧，压测接口清单方便发一下吗？我对着 PR #397 核完就能锁发布清单。'
        }
      ],
      projectDeltas: [
        {
          projectId: 'ut-core',
          name: 'ut-core',
          tone: 'online',
          line: 'PR #397 CI 4/4 全绿；子任务 live-ops 已完成，proto-v4 叙事时间线运行中（1m15s）；唯一待拍板为发版窗口口径。'
        },
        {
          projectId: 'xinghai-mou',
          name: '对外合作 · 星海备忘录',
          tone: 'pending',
          line: '陈默回传 v2 修订稿，排他与违约两处超底线；批注版 .docx（原件未改动）与三套退路推演 HTML 已生成。'
        }
      ],
      quietNote: 'ops-playbook、studio-web 昨晚至今无实质异动，静默不刷屏。',
      overdueChasing: [
        {
          id: 'ch-1',
          projectId: 'ut-core',
          person: '周牧',
          summary: '周牧答应周三发接口清单 · 已超 1 天',
          source: '飞书私聊 · 周牧 12-08 17:40',
          channel: '飞书私聊 · 周牧',
          target: '周牧（后端负责）',
          identity: 'owner',
          draftTitle: '催办：Noise NK 压测接口清单',
          draftBody: '周牧，周三约定的 Noise NK 压测接口清单方便发一下吗？今晚前我核完参数就收口。'
        },
        {
          id: 'ch-2',
          projectId: 'xinghai-mou',
          person: '陈默',
          summary: '陈默承诺周三晚回传星海条款修订意见 · 已超 14 小时',
          source: '飞书 · 星海合作对接群 12-09 18:10',
          channel: '邮件 · 星海合作备忘录',
          target: '陈默（星海合作方）',
          identity: 'owner',
          draftTitle: '跟进星海条款修订意见（3.2 / 5.4）',
          draftBody: '陈默好，v2 里 3.2 排他期与 5.4 违约上限两处还按旧稿留着，我们已把批注版标好，看今天方便对齐一下吗？'
        }
      ],
      privateLens: {
        badge: '今日一卦',
        readingId: 'rd-day-1210',
        hexTitle: '水风井 变 水天需',
        hexBrief: '静水深流、先固井壁再汲水；初爻动化需，宜守边界、不急于一步把话说死。',
        practice: '正在练的功课：做决定前先停半拍，不替对方把话说满',
        notice: '今天两处对外口径都偏急（发版窗口与星海排他条款），写回复前先停半拍，只写清底线与事实，把选择权留给对方。'
      }
    };

    var reflect = {
      periodLabel: '第 50 周复盘 · 12月4日 – 12月10日',
      unchattedArchived: false,
      messages: [
        {
          id: 'rev-1',
          kind: 'assistant',
          author: 'UnTread · 周复盘',
          time: '今晚 19:30',
          text: '先把这周（12/04–12/10）的真实痕迹理成 4 句事实，你不用从零回忆：\n1. **收口**：`ut-core` 落齐发件箱哈希锁（38/38 单测通过）与 PR #397 活页改造，拒绝了 1 份带套话的群发草稿并改成直给口径。\n2. **立边界**：周二（12-08）在法务内部群把星海 18 个月排他打回，明确 6 个月硬上限；昨晚熬到 23:40 连开 3 个分支后，今早主对话主动收束回两条主线。\n3. **留白**：周三晚去散步 40 分钟，回来后把桌面端铆钉噪点一次性删干净。\n4. **周初前瞻**：上周日周卦《地山谦》提醒「收而不散、不替人说满」，对照细节已摆在右侧互参活页。\n\n**只问一句感受**：周二把星海排他条款打回去重写那次，你当时心里是怎么定下边界的？另外这周哪一刻感觉最松快？'
        }
      ],
      timeline: [
        { date: '12-10 09:12', kind: '对话收敛', text: '早间主动把今日精力收束在 S1 活页与星海备忘录两条线，删掉其余并行分支。' },
        { date: '12-09 20:15', kind: '设计拍板', text: '散步回来后拍板彻底移除铆钉装饰，锁定 0px 细线网格 + Liquid Glass 浮起动词。' },
        { date: '12-08 19:24', kind: '改稿痕迹', text: '改写星海回复初稿：删去两段提前替对方找台阶的退路，直接写明 6 个月上限。' },
        { date: '12-06 23:40', kind: '耗能节点', text: '深夜遇到探针偶发超时，连续开了 3 个 worktree 并行排查，次日睡眠降至 6.1h。' },
        { date: '12-05 16:30', kind: '推进收口', text: '明确既有工具链 100% 归己方，未在 IP 边界上含糊让步。' }
      ],
      outlookReview: {
        createdAt: '上周日 12-07 19:30 冻结',
        frozenHash: '6d02a7f91c8e5504',
        hexSummary: '本周周卦：地山谦（静卦 · 收敛锋芒、守住本分）',
        outlookText: '本周两件事并行推进，留意「一着急就替对方把话和退路说满」，以及深夜连开多线导致次日精力发散。',
        feeling: ''
      },
      crosscheck: {
        promptVersion: 'cc-v0.25.2',
        frozenHash: '7a2c89e4b105d3f2',
        sources: ['事实时间线（5 条）', '本周周卦 · 地山谦', '身体底图（周二/周四睡眠）', '他人原话（林岚 / 陈默）'],
        agreements: [
          '周卦《地山谦》的「收而不散」与你周四早间主动砍掉多余分支的动作高度一致，删减后推进速度反而更快。',
          '周二打回 18 个月排他与改稿去套话，对应你正在练的功课「先停半拍、不替对方说满」。'
        ],
        divergences: [
          '事实记录显示 PR #397 与星海批注都推进得很顺，但身体底图在周二晚出现 6.1h 低谷——外在效率高、内在是否在暗耗，值得你自己感觉一下。'
        ],
        blindSpots: [
          '记录只能看到你周二把排他条款打了回去，看不到你当时心里是笃定松快，还是带着一点防备与紧绷。'
        ]
      },
      practice: {
        title: '做决定前先停半拍，不替对方把话说满',
        since: '2026-11-24',
        note: '仅在关键对外审批、合同边界与起局时轻提一句；不打卡、不打分。'
      },
      habits: [
        {
          id: 'hab-1',
          stage: 'guiding', // seen -> accepted -> guiding -> released
          title: '对方催口径时，习惯一口气替对方把退路和备选全写满',
          trigger: '群里或邮件被催促「先定一下」',
          reaction: '急着显得周全，把底线和备选方案一次全端出去',
          impact: '耗 · 对方往往直接按最低备选往下压，自己事后憋屈',
          newTry: '发前停半拍，只写事实与底线，留一步给对方回应',
          evidence: ['12-08 星海初稿改写', '12-04 发件箱改稿 #ob-09']
        },
        {
          id: 'hab-2',
          stage: 'seen',
          title: '深夜卡壳时容易连开多个分支同时改，反而拖慢收口',
          trigger: '22:30 后遇到偶发环境/探针报错',
          reaction: '同时建 2–3 个线程并开多条排查路线',
          impact: '耗 · 睡眠缩到 6h 左右，次日上午容易烦躁',
          newTry: '23:00 后只记 1 行现场快照，明早清静再拆',
          evidence: ['12-06 23:40 连续建 3 线程', '12-09 睡眠底图 6.1h']
        }
      ]
    };

    var divination = {
      mode: 'liuyao',
      questionDraft: '',
      activeReadingId: 'rd-day-1210',
      revisitDrafts: {},
      revisitFeelings: {},
      readings: [
        {
          id: 'rd-day-1210',
          lens: 'liuyao',
          badge: '今日日卦 · lens_day',
          title: '今日日卦 · 12-10',
          date: '12-10 07:50',
          horizon: 'day',
          period: '2026-12-10',
          question: '12月10日（周四）当日节律与留意',
          ganzhi: '丙午年 庚子月 戊申日（寅卯空）',
          mainHex: '水风井（震宫）',
          changedHex: '水天需（坤宫）',
          frozenHash: '9c4e18a2f7b031d5',
          engine: '本机确定性脚本 + offline_llm（零联网）',
          lines: [
            { pos: '上爻', beast: '朱雀', hidden: '', mainText: '父母 戊子水', yinYang: 'yin', move: '', shiYing: '', changedText: '父母 戊子水' },
            { pos: '五爻', beast: '青龙', hidden: '', mainText: '妻财 戊戌土', yinYang: 'yang', move: '', shiYing: '世', changedText: '妻财 戊戌土' },
            { pos: '四爻', beast: '玄武', hidden: '子孙 庚午火', mainText: '官鬼 戊申金', yinYang: 'yin', move: '', shiYing: '', changedText: '官鬼 戊申金' },
            { pos: '三爻', beast: '白虎', hidden: '', mainText: '官鬼 辛酉金', yinYang: 'yang', move: '', shiYing: '', changedText: '妻财 甲辰土' },
            { pos: '二爻', beast: '螣蛇', hidden: '兄弟 庚寅木', mainText: '父母 辛亥水', yinYang: 'yang', move: '', shiYing: '应', changedText: '兄弟 甲寅木' },
            { pos: '初爻', beast: '勾陈', hidden: '', mainText: '妻财 辛丑土', yinYang: 'yin', move: '×', shiYing: '', changedText: '父母 甲子水' }
          ],
          reading: '《井》之《需》：改邑不改井，初爻妻财发动化子水回头合。今天底子是稳的，适合把已有成果（PR #397、星海批注版）按部就班修井壁、等水清，而不必在细节未清时硬往前冲。',
          factView: '仅看事实面：今天核心工作都是「已有成果的收口与口径确认」，没有必须临场拍板的突发行情；放慢半拍核清条款与哈希锁收益最大。',
          notices: [
            '先固井壁再汲水：确认 docs/release-plan.md 与批注原件哈希再外发',
            '对应当前功课：回星海邮件时守住 6 个月边界，不急着把备选底牌一次亮完'
          ],
          revisitAt: '今晚 21:30 日复盘',
          revisits: []
        },
        {
          id: 'rd-xinghai-1208',
          lens: 'liuyao',
          badge: '问事起卦 · 到期回看',
          title: '星海合作边界 · 12-08',
          date: '12-08 19:05',
          horizon: null,
          period: null,
          question: '星海合作备忘录是否坚守 6 个月排他上限',
          ganzhi: '丙午年 庚子月 丙午日（寅卯空）',
          mainHex: '天水讼（离宫）',
          changedHex: '天风姤（乾宫）',
          frozenHash: '3f81d0c6e29a44b7',
          engine: '本机确定性脚本 + offline_llm（零联网）',
          lines: [
            { pos: '上爻', beast: '青龙', hidden: '', mainText: '子孙 壬戌土', yinYang: 'yang', move: '', shiYing: '', changedText: '子孙 壬戌土' },
            { pos: '五爻', beast: '玄武', hidden: '', mainText: '妻财 壬申金', yinYang: 'yang', move: '', shiYing: '', changedText: '妻财 壬申金' },
            { pos: '四爻', beast: '白虎', hidden: '', mainText: '兄弟 壬午火', yinYang: 'yang', move: '', shiYing: '世', changedText: '兄弟 壬午火' },
            { pos: '三爻', beast: '螣蛇', hidden: '官鬼 己亥水', mainText: '兄弟 戊午火', yinYang: 'yin', move: '×', shiYing: '', changedText: '妻财 辛酉金' },
            { pos: '二爻', beast: '勾陈', hidden: '', mainText: '子孙 戊辰土', yinYang: 'yang', move: '', shiYing: '', changedText: '官鬼 辛亥水' },
            { pos: '初爻', beast: '朱雀', hidden: '', mainText: '父母 戊寅木', yinYang: 'yin', move: '', shiYing: '应', changedText: '子孙 辛丑土' }
          ],
          reading: '《讼》之《姤》：有孚窒惕，中吉终凶。卦象提示条款拉扯本就会反复试探，世爻得日扶而应爻逢空，对方口头说得急、实则还没真拍板；此时立清书面边界、不接受口头承诺最合时宜。',
          factView: '仅基于事实：18 个月全行业排他无保底采购，明显损害明年合作弹性；坚守 6 个月上限并准备 4 周试点退路是纯理性最优解。',
          notices: [
            '对方大概率会再试探一次「先签后补协议」，提前把拒绝口径写顺',
            '态度温和、条款写死，不在口头上斗气'
          ],
          revisitAt: '周三晚 · 收到陈默 v2 后回看（已到期）',
          revisits: [
            { time: '12-10 15:25', feeling: '有感应', note: '陈默今天发来 v2 果然原话提议「先签框架再补补充协议」。提前写好批注版与三套退路后，心里完全没被带节奏。' }
          ]
        },
        {
          id: 'rd-week-1207',
          lens: 'liuyao',
          badge: '本周周卦 · lens_week',
          title: '本周周卦 · 12-07',
          date: '12-07 19:30',
          horizon: 'week',
          period: '2026-W50',
          question: '第 50 周（12/08–12/14）整周节律',
          ganzhi: '丙午年 庚子月 乙巳日（寅卯空）',
          mainHex: '地山谦（兑宫 · 静卦）',
          changedHex: '地山谦（无动爻）',
          frozenHash: '6d02a7f91c8e5504',
          engine: '本机确定性脚本 + offline_llm（零联网）',
          lines: [
            { pos: '上爻', beast: '玄武', hidden: '', mainText: '兄弟 癸酉金', yinYang: 'yin', move: '', shiYing: '', changedText: '兄弟 癸酉金' },
            { pos: '五爻', beast: '白虎', hidden: '', mainText: '子孙 癸亥水', yinYang: 'yin', move: '', shiYing: '世', changedText: '子孙 癸亥水' },
            { pos: '四爻', beast: '螣蛇', hidden: '', mainText: '父母 癸丑土', yinYang: 'yin', move: '', shiYing: '', changedText: '父母 癸丑土' },
            { pos: '三爻', beast: '勾陈', hidden: '', mainText: '兄弟 丙申金', yinYang: 'yang', move: '', shiYing: '', changedText: '兄弟 丙申金' },
            { pos: '二爻', beast: '朱雀', hidden: '妻财 丁卯木', mainText: '官鬼 丙午火', yinYang: 'yin', move: '', shiYing: '应', changedText: '官鬼 丙午火' },
            { pos: '初爻', beast: '青龙', hidden: '', mainText: '父母 丙辰土', yinYang: 'yin', move: '', shiYing: '', changedText: '父母 丙辰土' }
          ],
          reading: '《地山谦》静卦：裒多益寡、称物平施。整周无动爻，气口在「收而不散」——少开新坑，把手头已经在跑的收尾做透，就是这周最顺的走法。',
          factView: '仅基于事实：本周周四有发版窗口、同时要回应星海合同，精力本来就紧，主动做减法最实在。',
          notices: [
            '每天只保留最多 2 条主线推进，其余入分拣队列不抢焦点',
            '晚上 23:00 后不做新架构大改，留足睡眠'
          ],
          revisitAt: '周日 19:30 周复盘',
          revisits: []
        },
        {
          id: 'rd-month-1201',
          lens: 'ziwei',
          badge: '流月参看 · lens_month',
          title: '十二月流月参看 · 12-01',
          date: '12-01 06:00',
          horizon: 'month',
          period: '2026-12',
          question: '庚子月（2026年12月）流月气象与节奏',
          ganzhi: '虚构示例命盘（水二局）· 庚子流月 · 断网排盘',
          mainHex: '紫微流月 · 命宫天同化禄',
          changedHex: '对宫巨门 · 官禄天机',
          frozenHash: 'b27f41e8093c6a12',
          engine: '本机确定性脚本 + offline_llm（零联网）',
          palaces: [
            { palace: '流月命宫（子）', stars: '天同化禄 · 禄存', note: '主节奏宜缓不宜焦，越是从容收口，成事越顺。' },
            { palace: '流月官禄（辰）', stars: '天机 · 左辅', note: '方案迭代快，适合把复杂架构做减法、定清单一主线。' },
            { palace: '流月迁移（午）', stars: '巨门 · 陀罗', note: '对外沟通与条款文字容易咬文嚼字，白纸黑字写清楚即可。' },
            { palace: '流月疾厄（未）', stars: '廉贞 · 贪狼', note: '留意夜间思虑耗神与颈肩紧绷，适时散步松一松。' }
          ],
          reading: '十二月流月落天同化禄对巨门：外面声音杂、条款多，但内里只要不急、把每件事的边界写成简洁明了的书面事实，就能化繁为简。',
          factView: '仅基于事实：年末项目收口与跨年合作谈判叠加，书面留痕与精力节律管理是本月关键。',
          notices: [
            '重要对外消息一律走发件箱冷静 3 秒再发出',
            '每周留一次不带手机的 40 分钟散步'
          ],
          revisitAt: '12月31日 月复盘',
          revisits: []
        }
      ]
    };

    var seat = {
      mode: 'primary',
      epoch: 14,
      hubId: 'hub-94a7-c2e1',
      hubVersion: 'v0.30.0-dev+9f4c21a',
      relayStatus: 'Noise NK 端到端加密 · 12 ms',
      keychain: 'macOS Keychain（私钥不离机）',
      nodes: [
        { name: 'MacBook-Studio', role: '主节点（优先）', agent: 'agy 1.9.4', status: 'online', latency: '12 ms', warm: true },
        { name: 'VPS-Fallback', role: 'VPS 兜底节点', agent: 'claude-agent-acp 0.4.2', status: 'standby', latency: '38 ms', warm: false }
      ],
      probes: [
        { name: 'agy', version: '1.9.4', state: '实测通过 · 410 ms' },
        { name: 'claude-agent-acp', version: '0.4.2 (Node 22.14)', state: '实测通过 · 290 ms' },
        { name: 'lark-cli', version: '2.1.0', state: '实测通过 · 授权有效' },
        { name: 'ut-relay (Noise NK)', version: '0.30.0-dev', state: '握手正常 · 0 重放' }
      ],
      roles: [
        { role: 'main', desc: '主对话、项目线程', agent: 'agy', toolsClosed: false, isLight: false },
        { role: 'fallback', desc: 'Mac 离线 / 额度兜底', agent: 'claude-agent-acp', toolsClosed: false, isLight: false },
        { role: 'review', desc: '交叉复核（D23）', agent: 'agy / claude', toolsClosed: false, isLight: false },
        { role: 'triage', desc: '轻活 · 分拣与巡检', agent: 'agy', toolsClosed: false, isLight: true },
        { role: 'draft', desc: '轻活 · 代拟发件箱', agent: 'claude-agent-acp (haiku)', toolsClosed: true, isLight: true }
      ],
      devices: [
        { name: 'MacBook-Studio（桌面端）', role: 'Desktop', version: 'v0.30.0-dev+7b10e88', aligned: false, lastSeen: '当前在线' },
        { name: 'VPS-Hub（常驻主）', role: 'Hub', version: 'v0.30.0-dev+9f4c21a', aligned: true, lastSeen: '当前在线' },
        { name: 'Pixel-Work（预留 S2）', role: 'Android', version: '未配对', aligned: true, lastSeen: '—' }
      ],
      macOnlyFiles: ['~/Documents/季度复盘草稿.md（未入 git，兜底期标「等 Mac」）', '~/Desktop/白板手绘.png（本地）'],
      pairInvite: ''
    };

    var st = {
      dir: 'a',
      theme: 'light',
      palette: 'graphite',
      cmdkOpen: false,
      cmdkQuery: '',
      cmdkIndex: 0,
      seatModalOpen: false,
      seatModalTab: 'seat',
      toasts: [],

      // Dir A v8 Quiet Editorial Workbench
      aRoute: 'today', // 'today' | 'main' | 'project' | 'reflect'
      aProjectId: 'xinghai-mou',
      aProjectMode: 'dossier', // 'dossier' | 'thread'
      aProjectTab: 'thread',
      aThreadId: 't-core-1',
      aWaitingId: 'w-1',
      aReflectTab: 'review', // 'review' | 'liuyao' | 'ziwei' | 'bazi'
      aInspectorOpen: false, // Closed by default on 今日 & Project Dossier!
      aInspectorMode: null, // null | 'event' | 'artifact' | 'outbox' | 'waiting' | 'thread' | 'person' | 'reading'
      aActiveEventId: null,
      aActiveOutboxId: null,
      aActiveWaitingId: null,
      aTimelineFilter: 'all', // 'all' | 'blockers' | 'decisions' | 'lens'
      aHighlightDate: null,
      aEditingDef: false,
      aDefDraft: '',
      aDefCollapsed: false,
      aDossierComposerIntent: 'thread', // 'thread' | 'note'
      aStageRatio: 52,
      aInspectorTab: 'artifacts',
      aArtifactFilter: 'all',
      aActiveArtifactId: 'art-html-latency',
      aHtmlLens: 'fluid',
      aIframeNonce: 0,
      aShotIndex: 0,
      aShotMode: 'single',
      aCompareSplit: 50,
      aDiffMode: 'unified',
      aSelectedFileIdx: 0,
      aStepBarExpanded: false,
      aCtxMenuOpen: false,
      aAttachCounter: 0,
      aOpenDirCounter: 0,

      // Shared interactive toggles
      expandedTools: { 'tc-c1-1': false, 'tc-c1-2': false, 'tc-c1-3': false },
      editingOutboxDiff: {},
      composerDrafts: {},
      composerRefs: {}, // { [laneId]: [{ id, kind, label, artifactId, stepIdx }] }

      projects: projects,
      threads: threads,
      outbox: outbox,
      waiting: waiting,
      miscEvents: miscEvents,
      todayItems: todayItems,
      todaySummary: todaySummary,
      briefing: briefing,
      reflect: reflect,
      divination: divination,
      seat: seat
    };
    extendV7(st);
    return st;
  }

  // ==========================================================================
  // v7 · High-concurrency workload (12 projects · 4 groups · 25 threads),
  // people topology (KB Phase 2 contract), blocker response tracking,
  // Feishu interactive-card drafts, project-linked lens readings,
  // Ziwei 12-palace chart and Bazi pillars. Every name, organisation,
  // project and chart below is fictional.
  // ==========================================================================
  var V7_DAY_LABELS = { '12-10': '今天', '12-09': '周三', '12-08': '周二', '12-07': '周一', '12-06': '周日', '12-05': '周六', '12-04': '周五', '12-03': '上周四' };
  var V7_WEEK = ['12-04', '12-05', '12-06', '12-07', '12-08', '12-09', '12-10'];

  function v7Event(id, date, time, category, title, summary, source, speaker, text, extra) {
    var ev = {
      id: id,
      date: date,
      dayLabel: V7_DAY_LABELS[date] || '',
      time: time,
      category: category,
      title: title,
      summary: summary,
      source: source,
      channel: source,
      hasChat: false,
      attribution: '巡检自动归因：来自已关联来源「' + source + '」。',
      evidence: speaker ? [{ speaker: speaker, time: date + ' ' + time, text: text }] : []
    };
    if (extra) for (var k in extra) if (Object.prototype.hasOwnProperty.call(extra, k)) ev[k] = extra[k];
    return ev;
  }

  function v7Project(o) {
    return {
      id: o.id,
      name: o.name,
      kind: o.kind || 'non-code',
      domainLabel: o.domainLabel,
      health: o.health || 'normal',
      healthLabel: o.healthLabel,
      short: o.short,
      path: o.path,
      branch: o.branch || null,
      channelSummary: o.channelSummary,
      expanded: false,
      groupId: o.groupId,
      keyPeople: o.keyPeople || [],
      related: o.related || [],
      summaryLine: o.summaryLine,
      definition: { summary: o.definition, sources: '来源：' + o.channelSummary + ' · 每 2h 自动归纳', updatedAt: o.updatedAt || '20 分钟前' },
      verdict: { tone: o.health === 'red' ? 'red' : (o.health === 'amber' ? 'amber' : 'normal'), text: o.verdict, refs: o.refs || [] },
      events: o.events || [],
      patrol: { updatedAt: o.updatedAt || '20 分钟前', status: o.healthLabel, agent: 'claude · Haiku 5.5（关工具）', sources: [], sections: [], waitingOn: [], decisions: [] },
      actions: [{ id: 'act-' + o.id + '-patrol', label: '刷新巡检', cmd: 'ut patrol --project ' + o.id, node: 'Hub', desc: '重读关联来源并刷新档案' }]
    };
  }

  function v7Thread(id, projectId, title, status, text, extra) {
    var t = {
      id: id,
      projectId: projectId,
      title: title,
      role: 'main',
      agent: 'agy',
      model: 'agy:carbon-high',
      ctxPct: 12 + (title.length % 30),
      status: status,
      branch: null,
      worktree: null,
      snapshotRef: 'refs/ut/snap/' + id + '/e14/2',
      progress: { goal: title, done: '已带入项目档案与近 7 天事件上下文', next: status === 'running' ? '后台运行中，完成后回告' : '等你下一条指令' },
      artifacts: [],
      files: [],
      messages: [{ id: 'm-' + id + '-1', kind: 'assistant', author: 'agy · Gemini 4 Carbon (High)', time: status === 'running' ? '运行中' : '今天', text: text }]
    };
    if (extra) for (var k in extra) if (Object.prototype.hasOwnProperty.call(extra, k)) t[k] = extra[k];
    return t;
  }

  function v7Lines(rows) {
    // rows: [pos, beast, hidden, mainText, yinYang, move, shiYing, changedText]
    return rows.map(function (r) {
      return { pos: r[0], beast: r[1], hidden: r[2], mainText: r[3], yinYang: r[4], move: r[5], shiYing: r[6], changedText: r[7] };
    });
  }

  function extendV7(st) {
    // ---------- People (人 × 事 topology · KB entity links) ----------
    st.people = {
      xuhang: {
        id: 'xuhang', name: '许航', role: '现场实施', team: '华东交付组', org: '交付中心',
        chain: ['xuhang', 'zhoumu', 'sunqi'],
        groups: ['飞书 · 华东现场交付群', '飞书 · 华南仓储联调群'],
        projects: ['huadong-delivery', 'huanan-wms'],
        commitments: [
          { text: '今晚 22:00 前完成 B2 线回退并回传 30 分钟心跳曲线', due: '今晚 22:00', status: 'open', projectId: 'huadong-delivery', source: '飞书 · 华东现场交付群 17:40' },
          { text: '周五中午前催回安环部《夜间拷机值守授权单》', due: '周五 12:00', status: 'open', projectId: 'huadong-delivery', source: '邮件 · 12-09 15:20' },
          { text: '12-05 加装偏振片并复测 300 件', due: '12-05', status: 'done', projectId: 'huadong-delivery', source: '飞书 · 华东现场交付群 12-05' },
          { text: '12-06 交付 B1 线 500 件盲测报告', due: '12-06', status: 'done', projectId: 'huadong-delivery', source: '飞书 · 华东现场交付群 12-06' }
        ]
      },
      zhoumu: {
        id: 'zhoumu', name: '周牧', role: '交付负责人', team: '平台与协议组', org: '交付中心',
        chain: ['zhoumu', 'sunqi'],
        groups: ['飞书 · 华东现场交付群', '飞书 · 核心引擎协作群', '飞书 · 华南仓储联调群'],
        projects: ['huadong-delivery', 'huanan-wms', 'ut-core', 'ops-playbook'],
        commitments: [
          { text: '今晚发出 Noise NK 压测接口参数清单', due: '今晚', status: 'open', projectId: 'ut-core', source: '飞书私聊 · 12-10 18:02' },
          { text: '明天白天把心跳阈值改为可配置并离线回归', due: '12-11', status: 'open', projectId: 'huadong-delivery', source: '飞书 · 华东现场交付群 17:19' },
          { text: '周三中午前发压测接口清单（已顺延）', due: '12-09 12:00', status: 'overdue', projectId: 'ut-core', source: '飞书私聊 · 12-08 17:40' }
        ]
      },
      sunqi: {
        id: 'sunqi', name: '孙启', role: '交付总监', team: '交付中心', org: '交付中心',
        chain: ['sunqi'],
        groups: ['飞书 · 交付周会', '飞书 · 法务与商务内部群'],
        projects: ['huadong-delivery', 'huanan-wms', 'xibei-patrol', 'xinghai-mou'],
        commitments: [
          { text: '周五周会前确认华东尾款节点与验收签字人', due: '周五', status: 'open', projectId: 'huadong-delivery', source: '交付周会纪要 12-07' }
        ]
      },
      chenmo: {
        id: 'chenmo', name: '陈默', role: '商务经理', team: '星海科技 · 商务部', org: '星海科技（合作方）',
        chain: ['chenmo', 'hejin'],
        groups: ['飞书 · 星海合作对接群', '邮件 · tag:xinghai'],
        projects: ['xinghai-mou'],
        commitments: [
          { text: '周三晚前回传 v2 法务修订稿（实际顺延至 12-10 14:48）', due: '12-09 晚', status: 'done', projectId: 'xinghai-mou', source: '飞书 · 星海合作对接群 12-09 18:10' },
          { text: '收到底线回复后 2 个工作日内给出排他期修订意见', due: '待触发', status: 'open', projectId: 'xinghai-mou', source: '邮件 · 12-10 14:48' }
        ]
      },
      hejin: {
        id: 'hejin', name: '何谨', role: '商务总监', team: '星海科技 · 商务部', org: '星海科技（合作方）',
        chain: ['hejin'], groups: ['邮件 · tag:xinghai'], projects: ['xinghai-mou'], commitments: []
      },
      linlan: {
        id: 'linlan', name: '林岚', role: '质量与合规统筹', team: '质量与法务协同', org: '运营中心',
        chain: ['linlan', 'sunqi'],
        groups: ['飞书 · 法务与商务内部群', '飞书 · 核心引擎协作群', '飞书 · 华东现场交付群'],
        projects: ['xinghai-mou', 'huadong-delivery', 'ut-core', 'mobile-triage', 'yunxiu-channel', 'chenghu-lab'],
        commitments: [
          { text: '明午前完成附件 A《既有工具链排除清单》开源协议复核', due: '12-11 12:00', status: 'open', projectId: 'xinghai-mou', source: '飞书 · 法务与商务内部群 15:10' },
          { text: '今晚跑完离线重试回归脚本', due: '今晚', status: 'open', projectId: 'ut-core', source: '飞书 · 核心引擎协作群 16:05' },
          { text: '12-08 书面确认华东验收口径', due: '12-08', status: 'done', projectId: 'huadong-delivery', source: '会议纪要 12-08' }
        ]
      },
      songming: {
        id: 'songming', name: '宋明', role: '运维对接', team: '基础设施组', org: '平台中心',
        chain: ['songming', 'zhoumu', 'sunqi'],
        groups: ['飞书 · 华南仓储联调群', 'GitHub · Studio/ut-core'],
        projects: ['huanan-wms', 'ut-core', 'ops-playbook'],
        commitments: [
          { text: '确认华南 2 号库区出库接口库位编码映射', due: '今天 21:00', status: 'overdue', projectId: 'huanan-wms', source: '飞书 · 华南仓储联调群 15:02' },
          { text: '核对 probe_timeout_ms 调至 5000ms 与告警窗口', due: '12-09 上午', status: 'done', projectId: 'ut-core', source: 'GitHub · Issue #148' }
        ]
      },
      tangning: {
        id: 'tangning', name: '唐宁', role: '移动端负责人', team: '客户端组', org: '产品研发',
        chain: ['tangning', 'zhoumu', 'sunqi'],
        groups: ['飞书 · 移动端小组', '飞书 · 官网改版群'],
        projects: ['mobile-triage', 'studio-web'],
        commitments: [
          { text: '明早前补齐隐私清单剪贴板访问说明并重新提审', due: '12-11 10:00', status: 'open', projectId: 'mobile-triage', source: '飞书 · 移动端小组 13:20' },
          { text: '12-08 定稿官网首屏双主题', due: '12-08', status: 'done', projectId: 'studio-web', source: '飞书 · 官网改版群 12-08' }
        ]
      },
      guyuan: {
        id: 'guyuan', name: '顾远', role: '华南现场工程师', team: '华南交付组', org: '交付中心',
        chain: ['guyuan', 'zhoumu', 'sunqi'],
        groups: ['飞书 · 华南仓储联调群'],
        projects: ['huanan-wms', 'xibei-patrol'],
        commitments: [
          { text: '字段映射确认后当晚重跑 WMS 回放压测', due: '待宋明确认', status: 'open', projectId: 'huanan-wms', source: '飞书 · 华南仓储联调群 15:02' }
        ]
      },
      qiaoyi: {
        id: 'qiaoyi', name: '乔逸', role: '渠道经理', team: '云岫商贸 · 渠道部', org: '云岫商贸（合作方）',
        chain: ['qiaoyi'], groups: ['飞书 · 云岫渠道对接群'], projects: ['yunxiu-channel'],
        commitments: [{ text: '下周一前回传 Q1 返点阶梯签字版', due: '12-14', status: 'open', projectId: 'yunxiu-channel', source: '飞书 · 云岫渠道对接群 11:40' }]
      },
      jiangcheng: {
        id: 'jiangcheng', name: '江澄', role: '实验室联络人', team: '澄湖大学 · 智能制造实验室', org: '澄湖大学（合作方）',
        chain: ['jiangcheng'], groups: ['邮件 · tag:chenghu'], projects: ['chenghu-lab'],
        commitments: [{ text: '12 月 20 日前给出联合课题申报方向初稿', due: '12-20', status: 'open', projectId: 'chenghu-lab', source: '邮件 · 12-09' }]
      }
    };

    // ---------- Groups ----------
    st.groups = [
      { id: 'core', name: '核心交付' },
      { id: 'partner', name: '对外合作' },
      { id: 'rnd', name: '产品研发' },
      { id: 'long', name: '长线与个人' }
    ];

    // ---------- Existing three projects: grouping, key people, blocker tracking ----------
    function patch(pid, o) {
      var p = st.projects.filter(function (x) { return x.id === pid; })[0];
      if (!p) return null;
      for (var k in o) if (Object.prototype.hasOwnProperty.call(o, k)) p[k] = o[k];
      return p;
    }
    function patchEvent(p, eid, o) {
      var ev = (p.events || []).filter(function (x) { return x.id === eid; })[0];
      if (ev) for (var k in o) if (Object.prototype.hasOwnProperty.call(o, k)) ev[k] = o[k];
    }
    var hd = patch('huadong-delivery', { groupId: 'core', keyPeople: ['xuhang', 'zhoumu', 'linlan'], related: ['huanan-wms'], summaryLine: 'B1 满 48h 稳定；B2 升级后断连，今晚定是否回退' });
    patchEvent(hd, 'ev-hd-1210-1', { short: 'B2 断连', response: { state: 'none', label: '无人响应 · 3h' }, assignee: 'xuhang', watcher: 'zhoumu' });
    patchEvent(hd, 'ev-hd-1209-2', { short: '安环授权单', response: { state: 'acked', label: '已响应 · 处理中' }, assignee: 'xuhang', watcher: 'linlan' });
    patchEvent(hd, 'ev-hd-1203-1', { assignee: 'xuhang', watcher: 'zhoumu', response: { state: 'promised', label: '已闭环' } });
    var xh = patch('xinghai-mou', { groupId: 'partner', keyPeople: ['chenmo', 'linlan', 'sunqi'], related: ['yunxiu-channel'], summaryLine: '对方 v2 仍超两条底线，回复草稿等你发出' });
    patchEvent(xh, 'ev-xh-1210-1', { short: 'v2 超底线', response: { state: 'acked', label: '已响应 · 处理中' }, assignee: 'linlan', watcher: 'sunqi' });
    var ut = patch('ut-core', { groupId: 'rnd', keyPeople: ['zhoumu', 'linlan', 'songming'], related: ['mobile-triage', 'ops-playbook'], summaryLine: 'PR #397 全绿，只剩周四发版口径待定' });
    patchEvent(ut, 'ev-ut-1210-1', { short: '发版口径', response: { state: 'acked', label: '已响应 · 处理中' }, assignee: 'zhoumu', watcher: 'linlan' });
    patchEvent(ut, 'ev-ut-1209-2', { short: '压测清单', response: { state: 'promised', label: '已承诺今晚给' }, assignee: 'zhoumu', watcher: 'linlan' });
    // Expose people names in the fictional definitions
    hd.definition.summary = hd.definition.summary.replace('周牧（后端协议支持）', '周牧（交付负责人）').replace('林岚（验收测试统筹）', '林岚（质量与合规统筹）');

    // ---------- Nine more fictional projects ----------
    var extra = [
      v7Project({
        id: 'huanan-wms', name: '华南仓储改造', groupId: 'core', domainLabel: '现场交付', health: 'amber', healthLabel: '接口映射卡点', short: 'HN',
        path: '~/delivery/huanan-wms', channelSummary: '飞书 · 华南仓储联调群 · 邮箱 tag:huanan', keyPeople: ['guyuan', 'songming', 'zhoumu'], related: ['huadong-delivery'],
        summaryLine: 'AGV 调度联调完成；出库接口字段映射 5h 无人响应',
        definition: '华南二号仓 AGV 调度与旧 WMS 系统对接改造。目标是 12 月 24 日前完成 2 号库区出入库全链路回放压测并切换上线；边界是不改动旧 WMS 数据库，只走中间接口层。关键干系人：顾远（现场工程）、宋明（运维对接）、周牧（交付负责人）。',
        verdict: 'AGV 调度联调今天已在 2 号库区跑通，但出库接口的库位编码映射规则（旧系统四段式、新调度端三段式）需要宋明确认，15:02 提出后已 5 小时无人响应，直接卡住今晚的回放压测。建议提醒周牧盯进，或用机器人卡片在联调群正式催办。',
        refs: [{ label: '出库接口字段映射卡点', kind: 'event', eventId: 'ev-hn-1210-1' }],
        events: [
          v7Event('ev-hn-1210-1', '12-10', '15:02', 'blocker', '出库接口库位编码映射规则未确认（旧系统四段式 vs 新调度端三段式）', '回放压测被卡住；需宋明确认映射表后顾远才能重跑。', '飞书 · 华南仓储联调群', '顾远（华南现场）', '宋明，出库接口那边库位编码旧系统是「区-排-层-位」，新调度端只认三段，映射表得你这边确认一下，我今晚好重跑回放压测。', { blockerStatus: 'unresolved', short: '字段映射', response: { state: 'none', label: '无人响应 · 5h' }, assignee: 'songming', watcher: 'zhoumu' }),
          v7Event('ev-hn-1210-2', '12-10', '11:20', 'progress', '2 号库区 AGV 调度联调跑通，单趟平均 96s', '12 台 AGV 全部上线，避障与充电调度正常。', '飞书 · 华南仓储联调群', '顾远（华南现场）', '2 号库区 12 台车今天全部联调通过，单趟平均 96 秒，充电调度也没再打架。'),
          v7Event('ev-hn-1209-1', '12-09', '17:30', 'dynamic', '客户仓库主管确认周末可停仓 6 小时做切换演练', '演练窗口：周六 22:00 – 周日 04:00。', '邮件 · 华南客户仓库主管', '客户仓库主管（外部）', '周六晚 10 点到周日凌晨 4 点可以停仓，你们切换演练就放这个窗口。'),
          v7Event('ev-hn-1207-1', '12-07', '10:00', 'decision', '定下切换策略：先灰度 2 号库区，再全仓', '旧 WMS 保留只读 14 天作为回退兜底。', '交付周会纪要', '周牧（交付负责人）', '华南按库区灰度，先 2 号库区，旧 WMS 保留只读两周兜底。'),
          v7Event('ev-hn-1205-1', '12-05', '16:10', 'progress', '中间接口层完成入库链路改造并通过 2,000 单回放', '入库链路误差 0 单。', '飞书 · 华南仓储联调群', '顾远（华南现场）', '入库链路 2000 单回放全对，明天开始搞出库。')
        ]
      }),
      v7Project({
        id: 'xibei-patrol', name: '西北能源巡检', groupId: 'core', domainLabel: '现场交付', health: 'normal', healthLabel: '按计划巡检', short: 'XB',
        path: '~/delivery/xibei-patrol', channelSummary: '飞书 · 西北巡检项目群 · 邮箱 tag:xibei', keyPeople: ['sunqi', 'guyuan'],
        summaryLine: '第二轮无人机巡检完成，等月底复盘',
        definition: '西北风电场无人机巡检与缺陷识别服务。目标是 12 月完成两轮全场巡检并交付缺陷台账；边界是只做识别与台账，不承担维修调度。关键干系人：孙启（交付总监）、顾远（巡检支援）。',
        verdict: '第二轮全场巡检已于周二完成，识别出 3 处叶片前缘磨损已入台账；无卡点，月底复盘前保持静默。',
        events: [
          v7Event('ev-xb-1208-1', '12-08', '18:00', 'progress', '完成第二轮全场无人机巡检，识别 3 处叶片前缘磨损', '缺陷台账已同步客户运维部。', '飞书 · 西北巡检项目群', '顾远（巡检支援）', '第二轮 48 台风机巡完了，3 处前缘磨损已经进台账发给客户运维部。'),
          v7Event('ev-xb-1205-1', '12-05', '09:30', 'dynamic', '客户运维部要求缺陷台账增加经纬度字段', '下一版台账模板已调整。', '邮件 · 西北客户运维部', '客户运维部（外部）', '台账麻烦加上每处缺陷的经纬度，方便我们派单。'),
          v7Event('ev-xb-1204-1', '12-04', '14:00', 'decision', '确定 12 月第二轮巡检排期与航点', '避开 12-07 大风预警日。', '交付周会纪要', '孙启（交付总监）', '第二轮放周一周二，避开周日大风。')
        ]
      }),
      v7Project({
        id: 'yunxiu-channel', name: '云岫渠道联营', groupId: 'partner', domainLabel: '商务合作', health: 'normal', healthLabel: '报价确认中', short: 'YX',
        path: '~/deals/yunxiu', channelSummary: '飞书 · 云岫渠道对接群 · 邮箱 tag:yunxiu', keyPeople: ['qiaoyi', 'linlan'], related: ['xinghai-mou'],
        summaryLine: 'Q1 返点阶梯口头确认，等签字版',
        definition: '与云岫商贸（虚构渠道方）的 2027 Q1 渠道联营合作。目标是 12 月中旬前锁定返点阶梯与区域保护范围；边界是不给独家区域。关键干系人：乔逸（对方渠道经理）、林岚（合同复核）。',
        verdict: '乔逸今天口头确认 Q1 返点三档阶梯，签字版承诺下周一前回传；与星海排他条款无冲突，保持跟进即可。',
        events: [
          v7Event('ev-yx-1210-1', '12-10', '11:40', 'dynamic', '乔逸口头确认 Q1 返点三档阶梯，签字版下周一前回传', '阶梯：50 / 120 / 200 套。', '飞书 · 云岫渠道对接群', '乔逸（云岫渠道）', '返点三档我们这边认了，签字版下周一前给你。'),
          v7Event('ev-yx-1208-1', '12-08', '15:20', 'progress', '发出区域保护范围修订：只给华中两省优先权，不给独家', '与星海排他边界保持一致口径。', '邮件 · 我方发件', '我', '区域这块我们只能给华中两省的优先权，不做独家，和其他伙伴口径一致。'),
          v7Event('ev-yx-1206-1', '12-06', '10:10', 'dynamic', '收到云岫渠道联营意向书与首批铺货清单', '原件归档至 ~/deals/yunxiu。', '邮件 · 乔逸', '乔逸（云岫渠道）', '附件是联营意向书和首批铺货清单，麻烦看下。')
        ]
      }),
      v7Project({
        id: 'chenghu-lab', name: '澄湖联合实验室', groupId: 'partner', domainLabel: '产学合作', health: 'normal', healthLabel: '课题申报准备', short: 'CH',
        path: '~/deals/chenghu-lab', channelSummary: '邮箱 tag:chenghu · 本地目录 ~/deals/chenghu-lab', keyPeople: ['jiangcheng', 'linlan'],
        summaryLine: '申报方向初稿 12-20 前到，暂无动作',
        definition: '与澄湖大学智能制造实验室（虚构）共建联合课题。目标是 2027 年 1 月提交省级联合课题申报；边界是知识产权按合同约定比例共享，不涉及既有产品代码。关键干系人：江澄（实验室联络）、林岚（合同复核）。',
        verdict: '江澄承诺 12 月 20 日前给申报方向初稿，在此之前无需动作。',
        events: [
          v7Event('ev-ch-1209-1', '12-09', '16:00', 'dynamic', '江澄确认 12 月 20 日前给出联合课题申报方向初稿', '方向候选：产线视觉质检小样本学习。', '邮件 · 江澄', '江澄（澄湖实验室）', '申报方向我们组里再碰一次，20 号前给您初稿。'),
          v7Event('ev-ch-1205-1', '12-05', '14:30', 'progress', '完成联合实验室合作框架协议内部审阅', 'IP 共享比例条款已按我方模板修订。', '本地目录 · 合作框架协议', '林岚（质量与合规统筹）', '框架协议我过完了，IP 那条按咱们模板改了。')
        ]
      }),
      v7Project({
        id: 'studio-web', name: 'Studio 官网改版', groupId: 'rnd', kind: 'code', branch: 'web/hero-ink', domainLabel: '研发重构', health: 'normal', healthLabel: '首屏定稿', short: 'SW',
        path: '~/work/studio-web', channelSummary: 'GitHub Studio/studio-web · 飞书 · 官网改版群', keyPeople: ['tangning', 'linlan'], related: ['ut-core'],
        summaryLine: '首屏水墨留白定稿，静态构建检查通过',
        definition: 'Studio 官网信息架构与首屏改版。目标是随 v0.30 发版同步上线新首屏与下载页；边界是纯静态站，零第三方追踪脚本。关键干系人：唐宁（前端）、林岚（发布验收）。',
        verdict: '首屏水墨留白与双主题今天定稿，静态构建与 Lighthouse 检查通过，等 v0.30 发版日同步上线。',
        events: [
          v7Event('ev-sw-1210-1', '12-10', '10:05', 'progress', '首屏水墨留白与双主题定稿，Lighthouse 性能 99', '静态构建 1.8s，零第三方脚本。', 'GitHub · studio-web', 'CI Bot · studio-web', 'build ok · lighthouse perf 99 · a11y 100 · 0 third-party requests'),
          v7Event('ev-sw-1208-1', '12-08', '19:00', 'decision', '官网去掉所有第三方统计脚本，改用本地日志采样', '与产品「零外链」原则一致。', '飞书 · 官网改版群', '我', '官网不上任何第三方统计，用服务端日志抽样就够了。'),
          v7Event('ev-sw-1206-1', '12-06', '11:00', 'dynamic', '唐宁提交下载页信息架构草图（三档平台入口）', 'Mac / Windows / Linux 三入口。', '飞书 · 官网改版群', '唐宁（移动端负责人）', '下载页先放三个平台入口，安卓等 S2 再加。')
        ]
      }),
      v7Project({
        id: 'ops-playbook', name: '运维手册与切换演练', groupId: 'rnd', kind: 'code', branch: 'ops/cutover', domainLabel: '研发重构', health: 'normal', healthLabel: '静默', short: 'OP',
        path: '~/work/ops-playbook', channelSummary: 'GitHub Studio/ops-playbook · 飞书 · 基础设施群', keyPeople: ['songming', 'zhoumu'], related: ['ut-core'],
        summaryLine: '第二轮 shadow 切换演练通过，静默',
        definition: 'VPS 原子切换、回滚与值班手册。目标是 v0.30 发版前完成两轮 shadow 切换演练；边界是演练只在副本目录进行，不连线上长连接。关键干系人：宋明（运维）、周牧（交付负责人）。',
        verdict: '第二轮 shadow 切换演练通过（切换 10.8s），无卡点，静默不刷屏。',
        events: [
          v7Event('ev-op-1209-1', '12-09', '11:18', 'progress', '完成第二轮 --shadow 切换与回滚演练，切换耗时 10.8s', '未连线上飞书长连接。', 'GitHub · ops-playbook', '宋明（运维对接）', '第二轮演练过了，切换 10.8 秒，回滚一次成功。'),
          v7Event('ev-op-1204-1', '12-04', '15:00', 'dynamic', '值班手册新增「Mac 离线 60s 转 VPS 兜底」检查项', '与 ut-core 12-06 架构决定对齐。', 'GitHub · ops-playbook', '宋明（运维对接）', '值班手册加了离线兜底那一节。')
        ]
      }),
      v7Project({
        id: 'mobile-triage', name: '移动端轻量分拣', groupId: 'rnd', kind: 'code', branch: 'mobile/triage-s2', domainLabel: '研发重构', health: 'amber', healthLabel: '审核被拒', short: 'MB',
        path: '~/work/mobile-triage', channelSummary: 'GitHub Studio/mobile-triage · 飞书 · 移动端小组', keyPeople: ['tangning', 'linlan'], related: ['ut-core'],
        summaryLine: 'TestFlight 审核被拒，正在补隐私清单',
        definition: '移动端轻量分拣（S2 预研）：只做今日待定夺的查看与快速批复，不承载完整线程。目标是 12 月内完成内测分发；边界是不在手机端保存任何会话原文。关键干系人：唐宁（移动端）、林岚（发布验收）。',
        verdict: 'TestFlight 外部测试审核被拒，原因是隐私清单缺少剪贴板访问说明；唐宁已响应并在补，承诺明早前重新提审，不影响 v0.30 主线。',
        refs: [{ label: '审核被拒 · 隐私清单', kind: 'event', eventId: 'ev-mb-1210-1' }],
        events: [
          v7Event('ev-mb-1210-1', '12-10', '13:20', 'blocker', 'TestFlight 外部测试审核被拒：隐私清单缺少剪贴板访问说明', '唐宁已在补 PrivacyInfo 与权限说明文案。', '飞书 · 移动端小组', '唐宁（移动端负责人）', '审核被拒了，说隐私清单里没写剪贴板访问理由，我今晚补上，明早前重新提。', { blockerStatus: 'unresolved', short: '审核被拒', response: { state: 'acked', label: '已响应 · 处理中' }, assignee: 'tangning', watcher: 'linlan' }),
          v7Event('ev-mb-1210-2', '12-10', '09:40', 'progress', '分拣卡片左右滑批复手势完成，单测 24/24 通过', '误触率内测 1.2%。', 'GitHub · mobile-triage', 'CI Bot · mobile-triage', 'swipe-approve gestures merged · tests 24/24 passed'),
          v7Event('ev-mb-1209-1', '12-09', '20:30', 'dynamic', '内测用户反馈离线时批复按钮无提示', '已建 Issue #31 跟踪。', 'GitHub · Issue #31', '内测用户（匿名）', '离线的时候点批复没反应，也没提示。'),
          v7Event('ev-mb-1207-1', '12-07', '18:00', 'decision', '移动端不保存会话原文，只拉取待定夺摘要与哈希', '与 v0.30 隐私边界一致。', '飞书 · 移动端小组', '我', '手机端只拉摘要和哈希，原文一律不落盘。'),
          v7Event('ev-mb-1205-1', '12-05', '17:00', 'progress', '完成 S2 预研骨架与配对流程', '复用桌面端 Noise NK 配对。', 'GitHub · mobile-triage', '唐宁（移动端负责人）', '配对流程直接复用桌面端那套，骨架搭好了。')
        ]
      }),
      v7Project({
        id: 'writing-quiet', name: '长文写作《安静的工具》', groupId: 'long', domainLabel: '个人长线', health: 'normal', healthLabel: '第 3 章草稿', short: 'WR',
        path: '~/Documents/quiet-tools', channelSummary: '本地目录 ~/Documents/quiet-tools', keyPeople: [],
        summaryLine: '第 3 章初稿 4,200 字，周末再改',
        definition: '一本关于「安静的工具」的长文写作计划：记录做本地优先、低打扰软件的取舍。目标是 2027 年春天完成 8 章初稿；没有截止压力，按周推进。',
        verdict: '第 3 章「看不见的哈希锁」初稿 4,200 字，周末留 2 小时再改，不占工作日。',
        events: [
          v7Event('ev-wr-1209-1', '12-09', '22:10', 'progress', '第 3 章「看不见的哈希锁」初稿 4,200 字', '结构：为什么改稿必须重算哈希。', '本地目录 · quiet-tools', '我', '第三章初稿写完，先放两天再改。'),
          v7Event('ev-wr-1206-1', '12-06', '09:00', 'dynamic', '整理前两章读者反馈 6 条', '主要集中在「少打扰」的定义。', '本地目录 · quiet-tools', '我', '读者反馈主要在问「少打扰」到底怎么量化。')
        ]
      }),
      v7Project({
        id: 'study-room', name: '书房改造与作息', groupId: 'long', domainLabel: '个人长线', health: 'normal', healthLabel: '慢慢来', short: 'SR',
        path: '~/Documents/home', channelSummary: '本地目录 ~/Documents/home', keyPeople: [],
        summaryLine: '灯光定 3500K，下周装书架',
        definition: '把书房改成适合深度工作的空间，顺带调整作息：23:00 后不碰工作。没有截止日，按周末推进。',
        verdict: '灯光色温定为 3500K，下周末装书架；作息方面本周有 1 晚超过 23:30。',
        events: [
          v7Event('ev-sr-1207-1', '12-07', '15:00', 'decision', '书房灯光色温定为 3500K，桌面照度 500 lux', '下周末安装。', '本地目录 · home', '我', '灯就选 3500K 的，暖一点但不发黄。'),
          v7Event('ev-sr-1204-1', '12-04', '21:00', 'progress', '书架尺寸量好，订了两组 80cm 宽书架', '预计 12-13 到货。', '本地目录 · home', '我', '书架订好了，下周末到。')
        ]
      })
    ];
    // Order: group-sorted for the sidebar
    var order = ['huadong-delivery', 'huanan-wms', 'xibei-patrol', 'xinghai-mou', 'yunxiu-channel', 'chenghu-lab', 'ut-core', 'studio-web', 'ops-playbook', 'mobile-triage', 'writing-quiet', 'study-room'];
    var all = st.projects.concat(extra);
    st.projects = order.map(function (id) { return all.filter(function (p) { return p.id === id; })[0]; });
    st.projects.forEach(function (p) { p.expanded = false; });

    // ---------- Threads: 25 total, 3 running workers across 3 projects ----------
    if (st.threads['t-core-1']) st.threads['t-core-1'].status = 'idle';
    if (st.threads['t-web-1']) st.threads['t-web-1'].status = 'idle';
    if (st.threads['main']) st.threads['main'].title = '主对话';
    var nt = [
      v7Thread('t-hd-1', 'huadong-delivery', 'B2 回退预案与脚本核对', 'running', '正在核对 B2 线 v2.4.1 回退脚本与 OPC-UA 网关配置快照（3/5 步）。回退前会先导出当前心跳参数，完成后回告。', { workerBadge: 'Carbon High · ● 运行中 6m', ctxPct: 34 }),
      v7Thread('t-hd-2', 'huadong-delivery', '72h 拷机监控看板', 'idle', '72 小时拷机监控看板已就绪：心跳、节拍、误报率三条曲线，异常阈值与验收口径一致。'),
      v7Thread('t-hn-1', 'huanan-wms', 'WMS 接口回放压测', 'running', '入库链路 2,000 单回放已通过，正在等待出库字段映射确认后继续；目前先跑非出库链路的 6 个接口（4/6）。', { workerBadge: 'Neon High · ● 运行中 14m', ctxPct: 41 }),
      v7Thread('t-hn-2', 'huanan-wms', '库位编码映射表整理', 'idle', '已把旧系统四段式库位编码与新调度端三段式的差异整理成映射表草稿，等宋明确认。'),
      v7Thread('t-xb-1', 'xibei-patrol', '缺陷台账经纬度字段', 'done', '缺陷台账模板已增加经纬度字段，并回填了第二轮 3 处缺陷坐标。'),
      v7Thread('t-xinghai-2', 'xinghai-mou', '4 周无排他试点方案', 'idle', '已按 12-08 拍板准备 4 周无排他小试点方案：范围、验收口径与转正条件各一页。'),
      v7Thread('t-yx-1', 'yunxiu-channel', '渠道返点阶梯测算', 'idle', '三档返点阶梯（50 / 120 / 200 套）毛利测算完成，第三档仍保有 31% 毛利。'),
      v7Thread('t-ch-1', 'chenghu-lab', '联合课题申报书大纲', 'idle', '申报书大纲草拟完成：研究目标、技术路线、IP 分配三节，等江澄的方向初稿再细化。'),
      v7Thread('t-ops-2', 'ops-playbook', '切换演练复盘纪要', 'idle', '第二轮切换演练复盘纪要已生成：切换 10.8s，回滚 1 次成功，遗留 1 项告警阈值待调。'),
      v7Thread('t-mob-1', 'mobile-triage', '隐私清单补充与重新提审', 'review', '已补齐 PrivacyInfo 中剪贴板访问理由与权限说明文案，等你过目后提交重新审核。'),
      v7Thread('t-mob-2', 'mobile-triage', '分拣卡片手势交互', 'idle', '左右滑批复手势已合入，误触率 1.2%；下一步做长按查看原话。'),
      v7Thread('t-mob-3', 'mobile-triage', '离线批复提示 #31', 'idle', '离线状态下批复按钮会显示「已排队，联网后发出」提示，Issue #31 修复中。'),
      v7Thread('t-write-1', 'writing-quiet', '第 3 章结构梳理', 'idle', '第 3 章可以拆成三段：改稿为什么要重算哈希、人为什么需要亲手确认、安静不等于没有反馈。'),
      v7Thread('t-room-1', 'study-room', '灯光与收纳清单', 'idle', '已列出书房灯光与收纳采购清单，合计 6 项，预算内。')
    ];
    nt.forEach(function (t) { st.threads[t.id] = t; });

    // ---------- Outbox: format + version history; two bot Feishu-card drafts ----------
    st.outbox.forEach(function (ob) {
      ob.format = ob.format || 'text';
      ob.versions = ob.versions || [];
    });
    st.outbox.unshift(
      {
        id: 'ob-hd-card', projectId: 'huadong-delivery', laneId: 't-hd-1', identity: 'bot',
        channel: '飞书群 · 华东现场交付群', target: '华东现场交付群（12 人）', title: 'B2 线回退进度回执',
        format: 'card', versions: [], version: 1, status: 'queued_unsent', preflight: null,
        cites: ['飞书 · 华东现场交付群 17:12（许航报障）', '线程 · B2 回退预案与脚本核对'], createdAt: '19:05',
        card: {
          tone: 'red',
          header: '华东三号车间 · B2 线回退进度回执',
          tag: '执行中',
          fields: [['项目', '华东自动化交付'], ['当前状态', '回退执行中 · v2.4.2 → v2.4.1'], ['指派', '许航（现场实施）'], ['盯办', '周牧（交付负责人）'], ['完成时限', '今晚 22:00'], ['影响窗口', '明早 08:00 联合拷机']],
          md: '**结论**：B2 线今晚先回退至 v2.4.1，确保明早 72 小时联合拷机准时启动。\n- 回退完成后由许航回传 30 分钟心跳曲线截图\n- 心跳阈值可配置补丁明天白天离线回归，不在现场热更',
          note: 'UnTread 代发 · 回复本卡片即进入「B2 回退预案」线程',
          actions: [{ label: '已知悉', primary: true }, { label: '查看现场日志' }, { label: '申请支援' }]
        }
      },
      {
        id: 'ob-hn-card', projectId: 'huanan-wms', laneId: 't-hn-1', identity: 'bot',
        channel: '飞书群 · 华南仓储联调群', target: '华南仓储联调群（@宋明）', title: '催办：出库接口字段映射确认',
        format: 'card', versions: [], version: 1, status: 'queued_unsent', preflight: null,
        cites: ['飞书 · 华南仓储联调群 15:02（顾远）'], createdAt: '20:05',
        card: {
          tone: 'orange',
          header: '催办 · 出库接口库位编码映射',
          tag: '无人响应 5h',
          fields: [['项目', '华南仓储改造'], ['卡点', '库位编码规则不一致'], ['指派', '宋明（运维对接）'], ['盯办', '周牧（交付负责人）'], ['期望答复', '今天 21:00 前'], ['已等待', '5 小时']],
          md: '宋明你好，**华南 2 号库区出库接口**的库位编码映射还缺你这边确认：\n- 旧 WMS 用「区-排-层-位」四段，新调度端按三段识别\n- 确认后顾远今晚即可重跑回放压测',
          note: 'UnTread 代发 · 点「我来处理」将自动回告顾远',
          actions: [{ label: '我来处理', primary: true }, { label: '转交他人' }, { label: '约 15 分钟' }]
        }
      }
    );
    st.outbox.forEach(function (ob) {
      if (ob.format === 'card' && !ob.body) {
        ob.body = cardToPlain(ob.card);
        ob.originalBody = ob.body;
        ob.originalCard = JSON.parse(JSON.stringify(ob.card));
      }
    });

    // ---------- 今日 · pending decisions ----------
    st.todayItems = [
      st.todayItems.filter(function (t) { return t.id === 'ti-2'; })[0],
      { id: 'ti-hd-card', kind: 'outbox', outboxId: 'ob-hd-card', projectId: 'huadong-delivery', tag: '待批外发 · 机器人 · 飞书卡片', tone: 'amber', title: 'B2 线回退进度回执（发华东现场交付群）', meta: '华东自动化交付 · 结构化卡片 · SHA-256 哈希锁定', status: 'pending' },
      st.todayItems.filter(function (t) { return t.id === 'ti-1'; })[0],
      { id: 'ti-hn-card', kind: 'outbox', outboxId: 'ob-hn-card', projectId: 'huanan-wms', tag: '待批外发 · 机器人 · 催办卡片', tone: 'amber', title: '催办宋明：出库接口字段映射确认', meta: '华南仓储改造 · 无人响应 5h · 盯办 周牧', status: 'pending' },
      st.todayItems.filter(function (t) { return t.id === 'ti-3'; })[0]
    ].filter(Boolean);

    st.todaySummary.verdict = '12 个项目里 4 个需关注。最急的是华东交付 B2 线：建议今晚先回退 v2.4.1 保住明早 72 小时联合拷机，回执卡片已备好；华南仓储出库接口映射 5 小时无人响应，催办卡片待你确认；星海 v2 底线回复等你发出；移动端审核被拒，唐宁已在补隐私清单。其余 8 个项目按节奏推进，UnTread v0.30 研发主线全绿。';
    st.todaySummary.dayHex = '水风井 变 水天需';

    // ---------- v8 · 统一主对话与早报口径（12 项目 / 4 关注 / 5 待定夺） ----------
    st.briefing = {
      dateLabel: '12月10日 · 周四',
      generatedAt: '07:55',
      mustReply: [
        {
          id: 'br-hd',
          person: '许航',
          source: '飞书 · 华东现场交付群 17:12',
          projectId: 'huadong-delivery',
          threadId: 't-hd-1',
          summary: 'B2 线升级 v2.4.2 后机械臂断连 3 次（无人响应 3h），需定夺今晚先回退 v2.4.1 保明早 72h 联合拷机',
          channel: '飞书群 · 华东现场交付群',
          target: '华东现场交付群（12 人）',
          identity: 'bot',
          draftTitle: 'B2 线回退进度回执',
          draftBody: 'B2 线今晚先回退至 v2.4.1，确保明早 72 小时联合拷机准时启动；回退完成后由许航回传 30 分钟心跳曲线截图。',
          draftedOutboxId: 'ob-hd-card'
        },
        {
          id: 'br-xh',
          person: '陈默',
          source: '邮件 · 星海合作备忘录 v2 14:48',
          projectId: 'xinghai-mou',
          threadId: 't-xinghai-1',
          summary: '发来 v2 修订稿，仍写 18 个月排他与单方违约上限，试探「先签框架后补补充协议」',
          channel: '邮件 · 星海合作备忘录',
          target: '收件人：陈默（星海合作方）、抄送：林岚',
          identity: 'owner',
          draftTitle: '回复陈默：坚守 6 个月排他与违约对等底线',
          draftBody: '陈默好，v2 批注版已看完。排他期上限 6 个月（可附优先续约权），违约金按实付金额 100% 双方对等封顶，不走先签后补协议。两处对齐本周即签。',
          draftedOutboxId: 'ob-xinghai-1'
        },
        {
          id: 'br-ut',
          person: '林岚',
          source: '飞书 · 核心引擎协作群 16:05',
          projectId: 'ut-core',
          threadId: 't-core-1',
          summary: '等确认 UnTread v0.30 周四发版是否带离线队列重试（docs/release-plan.md 口径滞后）',
          channel: '飞书群 · 核心引擎协作群',
          target: '林岚及核心引擎协作群',
          identity: 'owner',
          draftTitle: '确认周四发版带离线重试',
          draftBody: '确认周四发版带上离线队列重试（PR #142 已全绿），docs/release-plan.md 我同步更新，测试组按周四窗口排。'
        }
      ],
      projectDeltas: [
        {
          projectId: 'huadong-delivery',
          name: '华东自动化交付',
          tone: 'danger',
          line: 'B1 满 48h 稳定；B2 线升级后断连 3 次（3h 无人响应），回退预案线程运行中，回执飞书卡片已入发件箱待确认。'
        },
        {
          projectId: 'huanan-wms',
          name: '华南仓储改造',
          tone: 'pending',
          line: '2 号库区 AGV 调度跑通；出库接口库位编码映射 5h 无人响应卡住回放压测，催办宋明的飞书卡片待你发出。'
        },
        {
          projectId: 'xinghai-mou',
          name: '星海战略合作',
          tone: 'pending',
          line: '陈默回传 v2 修订稿，排他与违约两处超底线；批注版 .docx（原件未改动）与三套退路推演 HTML 已就绪。'
        },
        {
          projectId: 'mobile-triage',
          name: '移动端轻量分拣',
          tone: 'pending',
          line: 'TestFlight 外部测试审核被拒（隐私清单缺少剪贴板说明），唐宁已响应并补齐文案，待你复核后重提。'
        },
        {
          projectId: 'ut-core',
          name: 'UnTread v0.30',
          tone: 'online',
          line: 'PR #397 CI 4/4 全绿；子任务 live-ops 已完成，proto-v4 叙事时间线运行中（1m15s）；仅剩周四发版窗口口径待确认。'
        }
      ],
      quietNote: '其余 7 个项目（西北能源巡检、云岫渠道联营、澄湖联合实验室、Studio 官网改版、运维手册与切换演练、长文写作、书房改造）昨晚至今无急迫异动，静默不刷屏。',
      overdueChasing: [
        {
          id: 'ch-hn',
          projectId: 'huanan-wms',
          person: '宋明',
          summary: '宋明未确认华南出库接口库位编码映射 · 已 5 小时无人响应（盯办：周牧）',
          source: '飞书 · 华南仓储联调群 15:02',
          channel: '飞书群 · 华南仓储联调群',
          target: '华南仓储联调群（@宋明）',
          identity: 'bot',
          draftTitle: '催办：出库接口字段映射确认',
          draftBody: '宋明你好，华南 2 号库区出库接口库位编码映射还缺你这边确认，确认后顾远今晚即可重跑回放压测。',
          draftedOutboxId: 'ob-hn-card'
        },
        {
          id: 'ch-1',
          projectId: 'ut-core',
          person: '周牧',
          summary: '周牧答应周三发 Noise NK 压测接口清单 · 已超 1 天',
          source: '飞书私聊 · 周牧 12-08 17:40',
          channel: '飞书私聊 · 周牧',
          target: '周牧（交付负责人）',
          identity: 'owner',
          draftTitle: '催办：Noise NK 压测接口清单',
          draftBody: '周牧，周三约定的 Noise NK 压测接口清单方便发一下吗？今晚前我核完参数就收口。'
        }
      ],
      privateLens: {
        badge: '今日一卦',
        readingId: 'rd-day-1210',
        hexTitle: '水风井 变 水天需',
        hexBrief: '静水深流、先固井壁再汲水；初爻动化需，宜守边界、不急于一步把话说死。',
        practice: '正在练的功课：做决定前先停半拍，不替对方把话说满',
        notice: '今天两处现场卡点（华东 B2 回退、华南字段映射）与星海排他条款叠加，写回复前先停半拍，只写清底线与事实，把选择权留给对方。'
      }
    };

    if (st.threads['main']) {
      if (st.threads['main'].artifacts && st.threads['main'].artifacts[0]) {
        st.threads['main'].artifacts[0].summary = '12 个项目巡检 · 4 项需关注 · 5 项待定夺 · 今日一卦';
      }
      st.threads['main'].messages = [
        {
          id: 'm-main-brief',
          kind: 'assistant',
          author: 'UnTread · 07:55 早报',
          time: '07:55',
          text: '**《12月10日 · 早报》已就绪。** 12 个项目里有 **4 个需关注**、**5 件事等你定夺**（华东 B2 线断连回退决策与回执卡片、华南仓储 5h 无人响应催办卡片、星海 v2 底线邮件、以及 1 条 S28 规则候选）；移动端审核被拒唐宁已在补隐私清单；其余 7 个项目静默推进，UnTread v0.30 研发主线全绿。\n\n今日一卦为《水风井》之《水天需》——配你正在练的功课「做决定前先停半拍，不替对方把话说满」，右侧活页已完整展开，点击任意项可直接打开待批草稿或转入项目档案：',
          artifactAnchors: [
            { artifactId: 'art-main-briefing', label: '《12月10日 · 今日早报》', meta: '12 项目巡检 · 5 待定夺 · 今日一卦' }
          ],
          tools: [
            {
              id: 'tc-main-1',
              name: 'untread.morning_briefing',
              summary: '汇总 12 个项目异动（4 项需关注）、5 条待定夺、2 条到期催办与今日 lens_day',
              badge: '12 项目 · 140ms',
              input: '{"date":"2026-12-10","projects":12,"include_private_lens":true,"quiet_unchanged":true}',
              output: 'huadong: red (B2) | huanan: amber (5h) | xinghai: amber (v2) | mobile: amber (review) | ut-core: green (proto-v4) | 7 quiet'
            }
          ]
        },
        {
          id: 'm-main-1',
          kind: 'user',
          time: '09:12',
          text: '早报收到了。今天先盯着华东 B2 回退、华南催办和星海 v2 底线，研发主线让 proto-v4 继续跑着，其他不铺开。'
        },
        {
          id: 'm-main-2',
          kind: 'assistant',
          author: 'agy · Gemini 4 Carbon (High)',
          time: '09:13',
          text: '好，今天就收在这几条关键线上：\n- **华东自动化交付 / B2 线断连**：回退预案线程正在核对 v2.4.1 脚本，发往华东现场交付群的回执飞书卡片已入发件箱。\n- **华南仓储改造 / 字段映射**：已 5 小时无人响应，催办宋明的飞书卡片已备好，盯办人周牧同步可见。\n- **星海战略合作 / v2 备忘录**：已在不改动原件前提下做好 5 处批注副本与战略推演 HTML，底线回复邮件等你确认发出。\n- **UnTread v0.30 与移动端**：PR #397 CI 4/4 全绿，`live-ops` 已完成、`proto-v4` 运行中，周四发版口径待确认；移动端隐私清单补稿已进待复核队列。\n\n另外，你近两天两次纠正「**先给结论、字少、别用比喻**」，已整理成一条 **规则候选卡（S28）** 放在「今日 › 待你定夺」（共 5 项），点一下就能收进长期规则。',
          artifactAnchors: [
            { artifactId: 'art-main-daily', label: 'daily-overview.html', meta: '12 项目晨间对照网页' }
          ]
        }
      ];
    }

    // ---------- Lens readings linked to projects ----------
    var div = st.divination;
    div.readings.forEach(function (r) {
      if (r.id === 'rd-xinghai-1208') { r.projectId = 'xinghai-mou'; r.topic = '排他条款边界'; r.title = '星海战略合作 · 排他条款边界'; }
      if (r.id === 'rd-day-1210') { r.topic = '今日日卦'; }
      if (r.id === 'rd-week-1207') { r.topic = '本周周卦'; }
      if (r.id === 'rd-month-1201') { r.topic = '十二月流月'; }
    });
    div.readings.splice(1, 0,
      {
        id: 'rd-hd-1210', lens: 'liuyao', badge: '问事起卦 · 项目参看', projectId: 'huadong-delivery', topic: '本周回退时机',
        title: '华东交付 · 本周回退时机', date: '12-10 17:40', horizon: null, period: null,
        question: 'B2 线今晚回退 v2.4.1，还是等热补丁',
        ganzhi: '丙午年 庚子月 戊申日（寅卯空）', mainHex: '雷水解（震宫）', changedHex: '雷地豫（震宫）', frozenHash: 'a51c07e94d2b8f36',
        engine: '本机确定性脚本 + offline_llm（零联网）',
        lines: v7Lines([
          ['上爻', '朱雀', '', '妻财 庚戌土', 'yin', '', '', '妻财 庚戌土'],
          ['五爻', '青龙', '', '官鬼 庚申金', 'yin', '', '应', '官鬼 庚申金'],
          ['四爻', '玄武', '', '子孙 庚午火', 'yang', '', '', '子孙 庚午火'],
          ['三爻', '白虎', '', '子孙 戊午火', 'yin', '', '', '子孙 乙卯木'],
          ['二爻', '螣蛇', '', '妻财 戊辰土', 'yang', '○', '世', '兄弟 乙巳火'],
          ['初爻', '勾陈', '父母 庚子水', '兄弟 戊寅木', 'yin', '', '', '妻财 乙未土']
        ]),
        reading: '《解》之《豫》：利西南，无所往，其来复吉。二爻世动化回头生，卦意是先把困住的结解开、回到原位，再图后动；放在今晚，就是先回退保住拷机窗口，补丁留到白天从容做。',
        factView: '仅看事实：B1 线 v2.4.1 已稳定 48 小时，B2 断连与 12-09 网闸周期调整高度相关；回退风险最低，热补丁需要连夜现场验证。',
        notices: ['先回退、后修补：今晚不在现场热更', '回退完成后让许航回传心跳曲线，作为明早拷机前的书面依据'],
        revisitAt: '12-12 拷机满 24h 后回看', revisits: []
      },
      {
        id: 'rd-ut-1209', lens: 'liuyao', badge: '问事起卦 · 项目参看', projectId: 'ut-core', topic: '周四发版窗口',
        title: 'UnTread v0.30 · 周四发版窗口', date: '12-09 21:10', horizon: null, period: null,
        question: '周四发版是否带上离线队列重试',
        ganzhi: '丙午年 庚子月 丁未日（寅卯空）', mainHex: '火天大有（乾宫）', changedHex: '火风鼎（离宫）', frozenHash: '5e93b7a20c6d14f8',
        engine: '本机确定性脚本 + offline_llm（零联网）',
        lines: v7Lines([
          ['上爻', '青龙', '', '官鬼 己巳火', 'yang', '', '应', '官鬼 己巳火'],
          ['五爻', '玄武', '', '父母 己未土', 'yin', '', '', '父母 己未土'],
          ['四爻', '白虎', '', '兄弟 己酉金', 'yang', '', '', '兄弟 己酉金'],
          ['三爻', '螣蛇', '', '父母 甲辰土', 'yang', '', '世', '父母 甲辰土'],
          ['二爻', '勾陈', '', '妻财 甲寅木', 'yang', '', '', '妻财 甲寅木'],
          ['初爻', '朱雀', '', '子孙 甲子水', 'yang', '○', '', '子孙 辛丑土']
        ]),
        reading: '《大有》之《鼎》：元亨。初爻动化鼎，取「鼎新」之意——准备充分、成果在手，宜按原定窗口推出；唯初爻主起步细节，回归脚本要跑完再定。',
        factView: '仅看事实：PR #142 已 38/38 单测通过，Noise NK 压测达标；唯一变量是今晚回归结果与周牧的压测参数清单。',
        notices: ['回归跑完再对外确认，不提前把话说死', '文档口径（release-plan.md）与群内口径同时更新'],
        revisitAt: '周四发版后回看', revisits: []
      }
    );

    // ---------- 复盘 · timeline entries woven with projects ----------
    var rf = st.reflect;
    rf.timeline.forEach(function (t) {
      if (t.date === '12-10 09:12') t.projectId = 'ut-core';
      if (t.date === '12-08 19:24') t.projectId = 'xinghai-mou';
      if (t.date === '12-06 23:40') t.projectId = 'ut-core';
      if (t.date === '12-05 16:30') t.projectId = 'xinghai-mou';
    });
    rf.timeline.splice(0, 0, { date: '12-10 17:30', kind: '现场取舍', text: 'B2 断连当晚选择先回退保拷机，而不是连夜热更——这次没有被「显得能干」推着走。', projectId: 'huadong-delivery' });
    rf.loopNote = '惯性小环只在你点「认可想改」后才会在相关场景轻提一句；不打卡、不打分。';

    // ---------- 紫微 · 十二宫方盘（虚构示例命盘） ----------
    st.ziwei = {
      title: '虚构示例命盘',
      meta: ['阳男', '水二局', '命主 贪狼', '身主 天相'],
      flowYear: '丙午流年', flowMonth: '庚子流月',
      palaces: [
        { branch: '子', stem: '甲', name: '命宫', major: [['天同', '禄']], minor: ['禄存'], daxian: '2–11', flags: ['流月命'], hl: true, note: '流月命宫天同化禄同度禄存：本月内里底气足，越是从容放缓半拍、把复杂事化简，推进越顺。' },
        { branch: '丑', stem: '乙', name: '父母', major: [['武曲', ''], ['天府', '']], minor: ['天魁'], daxian: '112–121', flags: [], note: '武曲天府守父母：对上汇报与制度审批偏重实据与数据口径，按书面清单对齐最省力。' },
        { branch: '寅', stem: '甲', name: '福德', major: [['太阳', ''], ['太阴', '科']], minor: ['文昌'], daxian: '102–111', flags: [], note: '日月同临且太阴化科：静处思考、书面复盘与留白散步最能补回心力。' },
        { branch: '卯', stem: '乙', name: '田宅', major: [['天相', '']], minor: [], daxian: '92–101', flags: [], note: '天相守田宅：居住与工作环境宜整洁有序，书房灯光与收纳改造按周末节奏推进即可。' },
        { branch: '辰', stem: '丙', name: '官禄', major: [['天机', '权']], minor: ['左辅'], daxian: '82–91', flags: ['事业'], hl: true, note: '天机化权配左辅：思路快、方案多，本月重在做减法与定主线，避免同时铺开过多并行分支。' },
        { branch: '巳', stem: '丁', name: '交友', major: [['紫微', ''], ['七杀', '']], minor: ['右弼'], daxian: '72–81', flags: [], note: '紫微七杀会右弼：合作方与外部对象气势强、试探多，立清书面边界、温和而不让底线。' },
        { branch: '午', stem: '戊', name: '迁移', major: [['巨门', '忌']], minor: ['陀罗'], daxian: '62–71', flags: ['迁移'], hl: true, note: '巨门化忌遇陀罗：外出沟通与书面往来易生字面歧义，日期、前提与退出条件务必写透。' },
        { branch: '未', stem: '己', name: '疾厄', major: [['廉贞', ''], ['贪狼', '']], minor: [], daxian: '52–61', flags: [], note: '廉贞贪狼居疾厄：留意深夜思虑耗神与颈肩紧绷，23:00 后收工比连夜硬扛更划得来。' },
        { branch: '申', stem: '庚', name: '财帛', major: [['天梁', '']], minor: ['天钺'], daxian: '42–51', flags: ['大限'], note: '天梁守财帛且逢大限：以稳健交付与长期信誉见效，不急于在条款吃亏的情况下硬签单。' },
        { branch: '酉', stem: '辛', name: '子女', major: [], minor: ['文曲'], daxian: '32–41', flags: [], note: '本宫借对宫天相、伴文曲：带团队与协作者宜用清晰示例和结构化卡片，少靠口头暗示。' },
        { branch: '戌', stem: '壬', name: '夫妻', major: [['破军', '']], minor: ['火星'], daxian: '22–31', flags: [], note: '破军火星居戌：面对突发变化容易一时上头，遇到紧绷情境先停半拍再回应。' },
        { branch: '亥', stem: '癸', name: '兄弟', major: [], minor: ['擎羊'], daxian: '12–21', flags: [], note: '本宫借对宫紫杀、伴擎羊：平级协作与跨组催办直言事实即可，避免情绪摩擦。' }
      ],
      monthFocus: '十二月庚子流月，流月命宫落子宫天同化禄，对宫巨门化忌：外面声音杂、条款多，内里宜缓不宜焦。放在工作上，就是对外文字写准、节奏放慢半拍，把每件事的边界写成简洁明了的书面事实。',
      focus: [
        { branch: '辰', palace: '官禄宫 · 辰', stars: '天机化权 · 左辅', title: '事业：方案迭代快，易多线并进', text: '本月收口的事多，天机化权利于做减法、定主线。UnTread v0.30 发版与华东交付签收各保一条主线，其余进分拣队列，不抢焦点。', projects: ['ut-core', 'huadong-delivery'] },
        { branch: '巳', palace: '交友宫 · 巳', stars: '紫微 · 七杀 · 右弼', title: '合作：对方强势，话语权拉扯', text: '合作方声音大、试探多。星海排他条款按书面边界走，温和但不在口头让步；云岫保持现有区域口径。', projects: ['xinghai-mou', 'yunxiu-channel'] },
        { branch: '午', palace: '迁移宫 · 午', stars: '巨门化忌 · 陀罗', title: '外出与对外沟通：字面误解多', text: '出差现场与对外邮件都容易生字面误会，日期、前提与退出条件一律写明；华东现场的回执用结构化卡片，不靠口头传话。', projects: ['huadong-delivery', 'xinghai-mou'] }
      ],
      quiet: '紫微只作节奏参看，不替你做决定；冻结后只追加回看感受。'
    };

    // ---------- 八字 · 四柱（虚构示例） ----------
    st.bazi = {
      title: '虚构示例八字 · 乾造',
      pillars: [
        { label: '年柱', god: '七杀', stem: '戊', branch: '辰', hidden: '戊 乙 癸', nayin: '大林木' },
        { label: '月柱', god: '伤官', stem: '乙', branch: '卯', hidden: '乙', nayin: '大溪水' },
        { label: '日柱', god: '日主', stem: '壬', branch: '子', hidden: '癸', nayin: '桑柘木', isDay: true },
        { label: '时柱', god: '正财', stem: '丁', branch: '未', hidden: '己 丁 乙', nayin: '天河水' }
      ],
      flows: [
        { label: '大运', god: '正印', stem: '辛', branch: '亥', hidden: '壬 甲', nayin: '钗钏金', range: '34–43 岁' },
        { label: '流年', god: '偏财', stem: '丙', branch: '午', hidden: '丁 己', nayin: '天河水', range: '2026' }
      ],
      dayMaster: '壬水日主，生于卯月木旺之时，水气外泄偏多，喜金水相生、忌火土过重。',
      elements: [
        { k: '木', v: 32, note: '伤官旺 · 表达与创造' },
        { k: '火', v: 14, note: '财星 · 资源与节奏' },
        { k: '土', v: 24, note: '官杀 · 规则与压力' },
        { k: '金', v: 8, note: '印星偏弱 · 休整与吸收' },
        { k: '水', v: 22, note: '比劫 · 自身底气' }
      ],
      rhythm: [
        { period: '12 月 · 庚子月', tone: 'nourish', label: '易养', text: '金水相生，底气回升，适合收口与书面定边界。', work: '对照：华东拷机签收、星海签字节点都落在本月' },
        { period: '1 月 · 辛丑月', tone: 'steady', label: '平稳', text: '土金并见，宜整理复盘、写规划，不宜开新坑。', work: '对照：UnTread v0.31 规划与年度复盘' },
        { period: '2 月 · 壬寅月', tone: 'drain', label: '易耗', text: '木气泄身，容易急躁、想一口气做完。', work: '对照：春节前出差与多线并行，提前减少并行线' },
        { period: '3 月 · 癸卯月', tone: 'drain', label: '易耗', text: '伤官更旺，表达欲强，留意对外口径过满。', work: '对照：对外合作续约季，发前停半拍' }
      ],
      drain: ['深夜连开多个分支排查（12-06 23:40）', '被催口径时一次把退路说满', '连续出差现场 3 天以上'],
      nourish: ['不带手机的 40 分钟散步', '先写事实再写判断的书面复盘', '23:00 前收工'],
      luck: [
        { range: '4–13', gz: '甲寅', god: '食神', hidden: '甲 丙 戊', nayin: '大溪水', years: '1994–2003', stage: '早年外放 · 好奇摸索', note: '食神当令，表达与动手欲强，打下自主探索的底色。' },
        { range: '14–23', gz: '癸丑', god: '劫财', hidden: '己 癸 辛', nayin: '桑柘木', years: '2004–2013', stage: '求学积淀 · 承压塑形', note: '水土并见，在规则与竞争中补齐系统训练，学会稳住节奏。' },
        { range: '24–33', gz: '壬子', god: '比肩', hidden: '癸', nayin: '桑柘木', years: '2014–2023', stage: '比劫助身 · 独立起势', note: '水气回旺、主见清晰，适合靠硬本事独立扛起产品与交付主线。' },
        { range: '34–43', gz: '辛亥', god: '正印', hidden: '壬 甲', nayin: '钗钏金', years: '2024–2033', stage: '当前大运 · 金水相生 · 收口沉淀', note: '正印贴身补足原局金水，重心从单点冲锋转向体系化收口、立规则与长期信誉积累。', current: true },
        { range: '44–53', gz: '庚戌', god: '偏印', hidden: '戊 辛 丁', nayin: '钗钏金', years: '2034–2043', stage: '偏印生身 · 承重拓局', note: '印星护身而土气加重，适合在清晰边界内承担更大协同盘面，忌事必躬亲。' },
        { range: '54–63', gz: '己酉', god: '正官', hidden: '辛', nayin: '大驿土', years: '2044–2053', stage: '官印相生 · 稳守成局', note: '正官坐酉金印地，名实相符，重在传承方法论与守住长期作品品质。' },
        { range: '64–73', gz: '戊申', god: '七杀', hidden: '庚 壬 戊', nayin: '大驿土', years: '2054–2063', stage: '杀印相生 · 从容交棒', note: '申金长生助水，外在事务渐退二线，适合顾问式把关与写作整理。' },
        { range: '74–83', gz: '丁未', god: '正财', hidden: '己 丁 乙', nayin: '天河水', years: '2064–2073', stage: '财星温和 · 安养留白', note: '丁壬相合，心境趋缓，重在日常起居节律与安养留白。' }
      ],
      years: [
        { year: '2026', gz: '丙午', note: '偏财透出，机会多、易分心；本年重在收而不散。', current: true },
        { year: '2027', gz: '丁未', note: '正财合日主，宜稳定合作、少开新线。' },
        { year: '2028', gz: '戊申', note: '七杀生印，压力转为助力，适合承担更大范围。' }
      ],
      quiet: '八字只作节律参看，与复盘中的真实精力痕迹并列对照，不打分、不定论。'
    };

    // ---------- v7/v8 UI state ----------
    st.aGroupCollapsed = {};
    st.aExpandedProjects = {};
    st.aSidebarFilter = '';
    st.aSidebarActiveOnly = false;
    st.aRunningPopOpen = false;
    st.aShowAllThreads = {};
    st.aBoardTab = 'attention';
    st.aActivePersonId = null;
    st.aActiveReadingId = null;
    st.aZiweiPalace = null;
    st.aBaziLuckIdx = 3;
    st.obRevDrafts = {};
    st.obRevPending = {};
    st.obRevDiff = {};
    st.obCardEdit = {};
  }

  function cardToPlain(card) {
    if (!card) return '';
    var head = ['【' + card.header + '】' + (card.tag ? ' ' + card.tag : '')];
    (card.fields || []).forEach(function (f) { head.push(f[0] + '：' + f[1]); });
    var md = String(card.md || '');
    return md ? head.join('\n') + '\n\n' + md : head.join('\n');
  }

  global.UTData = {
    cardToPlain: cardToPlain,
    e3LogoSvg: e3LogoSvg,
    sha256Hex: sha256Hex,
    MODEL_PRESETS: MODEL_PRESETS,
    getModelPreset: getModelPreset,
    castLocalHexagram: castLocalHexagram,
    createInitialState: createInitialState
  };
})(window);
